// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Copy-backed capture of a client buffer into a server's address space.
//!
//! A cross-process capture allocates kernel-owned frames, copies the client range into them (so
//! the server never maps client memory), maps those frames into the server at a reserved window
//! and copies them back to the still-mapped client pages when a writable request completes. The
//! capture owns its frames until the request is retired; a client that unmaps its range only
//! loses the copy-back, never the server's snapshot.
//!
//! Client cancellation keeps a delivered capture mapped until the server exits or a queued
//! cancelled entry is skipped by `RECV`, so a server that is still touching the buffer sees
//! live kernel-owned memory. Server death releases the frames after the client has been woken.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::prot;
use raven_rmm::{MapError, PageFlags, PageList, PhysAddr, VirtAddr};

use crate::memory::frame;
use crate::memory::table_retire;
use crate::memory::uspace::{ObjectMapping, capture_window, trace_s928};
use crate::process::Process;

use super::protocol::MAX_TRANSFER;

/// Page size.
const PAGE: u64 = 4096;

/// Direction of a cross-process capture relative to the server.
///
/// The kernel copies only the client bytes the protocol operation actually transfers: an input
/// capture starts from the requested client range, an output capture starts zeroed and a
/// bidirectional capture starts from the range and copies the validated result back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// The server only reads the client's bytes (`WRITE` request, `CALL` request).
    Input,
    /// The server only writes the client's buffer (`READ`, `FSTAT`, `CALL` response).
    Output,
    /// The server reads the initial range and writes a result (`InOut`).
    InOut,
}

impl Direction {
    /// True when the client's requested range is copied into the capture at create.
    const fn copies_in(self) -> bool {
        matches!(self, Self::Input | Self::InOut)
    }

    /// True when the server's validated result is copied back to the client.
    const fn copies_back(self) -> bool {
        matches!(self, Self::Output | Self::InOut)
    }
}

/// Kernel-owned capture frames currently in use (debug leak probe).
static CAPTURE_FRAMES: AtomicU64 = AtomicU64::new(0);

/// K147 stage-trace counters (first 64 captures each way).
static K147_CREATE: AtomicU64 = AtomicU64::new(0);
static K147_DROP: AtomicU64 = AtomicU64::new(0);
static K147_COPYBACK: AtomicU64 = AtomicU64::new(0);

/// Number of capture frames currently owned by live captures.
pub fn frames_in_use() -> u64 {
    CAPTURE_FRAMES.load(Ordering::Acquire)
}

/// Pages in one capture-window slot.
const SLOT_PAGES: usize = (capture_window::SLOT_SIZE / PAGE) as usize;
/// Frames requested per allocator lock in one capture batch.
///
/// The heap uses the same bounded batch size. A capture is at most one window slot (1024 pages),
/// so a large capture takes 16 lock windows, never one per page; each batch is zeroed after the
/// allocator lock is released.
const CAPTURE_BATCH_FRAMES: usize = 64;
/// 64-bit words in one slot's page bitmap.
const SLOT_WORDS: usize = SLOT_PAGES.div_ceil(64);

const _: () = {
    assert!(SLOT_PAGES > 0);
    assert!(SLOT_PAGES.is_multiple_of(64));
};

/// A contiguous page range inside one capture-window slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlotRange {
    slot: usize,
    page: usize,
    pages: u64,
}

/// Kernel-wide capture-slot counters.
///
/// A `CALL` holds a request and a reply capture at once. Captures share a 4 MiB slot by page
/// range, so the page counters are the capacity signal and the capture counters are the
/// request-lifetime signal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotStats {
    /// Successful capture acquisitions since boot.
    pub acquires: u64,
    /// Capture releases since boot.
    pub releases: u64,
    /// Captures currently held across every server.
    pub active: usize,
    /// Highest `active` value observed.
    pub peak: usize,
    /// Capture pages currently mapped across every server.
    pub pages: usize,
    /// Highest `pages` value observed.
    pub page_peak: usize,
}

/// Per-process capture-pool usage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapturePoolStats {
    /// Live captures.
    pub captures: usize,
    /// Highest number of live captures.
    pub capture_peak: usize,
    /// Live capture pages.
    pub pages: usize,
    /// Highest number of live capture pages.
    pub page_peak: usize,
}

static SLOT_ACQUIRES: AtomicU64 = AtomicU64::new(0);
static SLOT_RELEASES: AtomicU64 = AtomicU64::new(0);
static SLOTS_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static SLOTS_PEAK: AtomicUsize = AtomicUsize::new(0);
static PAGES_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static PAGES_PEAK: AtomicUsize = AtomicUsize::new(0);

/// Snapshot the kernel-wide capture-slot counters.
pub fn slot_stats() -> SlotStats {
    SlotStats {
        acquires: SLOT_ACQUIRES.load(Ordering::Acquire),
        releases: SLOT_RELEASES.load(Ordering::Acquire),
        active: SLOTS_ACTIVE.load(Ordering::Acquire),
        peak: SLOTS_PEAK.load(Ordering::Acquire),
        pages: PAGES_ACTIVE.load(Ordering::Acquire),
        page_peak: PAGES_PEAK.load(Ordering::Acquire),
    }
}

fn slot_page_used(bits: &[u64; SLOT_WORDS], page: usize) -> bool {
    let Some(word) = bits.get(page / 64) else {
        return true;
    };
    word & (1u64 << (page % 64)) != 0
}

fn set_slot_page(bits: &mut [u64; SLOT_WORDS], page: usize, used: bool) {
    let Some(word) = bits.get_mut(page / 64) else {
        return;
    };
    let mask = 1u64 << (page % 64);
    if used {
        *word |= mask;
    } else {
        *word &= !mask;
    }
}

fn find_slot_run(bits: &[u64; SLOT_WORDS], pages: usize) -> Option<usize> {
    let mut run = 0usize;
    let mut start = 0usize;
    for page in 0..SLOT_PAGES {
        if slot_page_used(bits, page) {
            run = 0;
            continue;
        }
        if run == 0 {
            start = page;
        }
        run = run.saturating_add(1);
        if run == pages {
            return Some(start);
        }
    }
    None
}

/// Per-process allocation state for capture slots.
///
/// Captures are packed by page range into the fixed virtual slots. A `CALL` therefore does not
/// need two whole 4 MiB slots for its request and reply captures; both fit in the same slot when
/// their combined pages fit, while the slot bitmap keeps each range exclusive.
pub struct CaptureSlots {
    used: [[u64; SLOT_WORDS]; capture_window::SLOTS],
    live: usize,
    live_pages: usize,
    peak: usize,
    page_peak: usize,
}

impl CaptureSlots {
    /// Empty allocator.
    pub const fn new() -> Self {
        Self {
            used: [[0; SLOT_WORDS]; capture_window::SLOTS],
            live: 0,
            live_pages: 0,
            peak: 0,
            page_peak: 0,
        }
    }

    /// Allocate one contiguous page range large enough for `pages` pages.
    fn acquire(&mut self, pages: u64) -> Option<SlotRange> {
        let pages = usize::try_from(pages).ok()?;
        if pages == 0 || pages > SLOT_PAGES {
            return None;
        }
        for slot in 0..capture_window::SLOTS {
            let Some(bits) = self.used.get(slot) else {
                continue;
            };
            let Some(start) = find_slot_run(bits, pages) else {
                continue;
            };
            let Some(bits) = self.used.get_mut(slot) else {
                continue;
            };
            for page in start..start.saturating_add(pages) {
                set_slot_page(bits, page, true);
            }
            self.live = self.live.saturating_add(1);
            self.live_pages = self.live_pages.saturating_add(pages);
            self.peak = self.peak.max(self.live);
            self.page_peak = self.page_peak.max(self.live_pages);
            SLOT_ACQUIRES.fetch_add(1, Ordering::AcqRel);
            let active = SLOTS_ACTIVE
                .fetch_add(1, Ordering::AcqRel)
                .saturating_add(1);
            SLOTS_PEAK.fetch_max(active, Ordering::AcqRel);
            let pages_active = PAGES_ACTIVE
                .fetch_add(pages, Ordering::AcqRel)
                .saturating_add(pages);
            PAGES_PEAK.fetch_max(pages_active, Ordering::AcqRel);
            return Some(SlotRange {
                slot,
                page: start,
                pages: u64::try_from(pages).unwrap_or(u64::MAX),
            });
        }
        None
    }

    /// Release a page range.
    ///
    /// Releasing an already-free range is a programming error: a `Capture` must release its
    /// range exactly once. In release builds a second release is a no-op, so a latent double
    /// drop cannot underflow the counters or hand the same pages to another capture.
    fn release(&mut self, range: SlotRange) {
        let pages = usize::try_from(range.pages).unwrap_or(usize::MAX);
        let mut released = 0usize;
        if let Some(bits) = self.used.get_mut(range.slot) {
            for page in range.page..range.page.saturating_add(pages) {
                if slot_page_used(bits, page) {
                    set_slot_page(bits, page, false);
                    released = released.saturating_add(1);
                }
            }
        }
        if released == 0 {
            return;
        }
        self.live = self.live.saturating_sub(1);
        self.live_pages = self.live_pages.saturating_sub(released);
        SLOT_RELEASES.fetch_add(1, Ordering::AcqRel);
        let previous = SLOTS_ACTIVE.fetch_sub(1, Ordering::AcqRel);
        if previous == 0 {
            // A release without a matching acquire must not wrap the counter.
            SLOTS_ACTIVE.store(0, Ordering::Release);
        }
        let previous_pages = PAGES_ACTIVE.fetch_sub(released, Ordering::AcqRel);
        if previous_pages < released {
            PAGES_ACTIVE.store(0, Ordering::Release);
        }
    }

    /// This process's capture-pool usage.
    pub fn stats(&self) -> CapturePoolStats {
        CapturePoolStats {
            captures: self.live,
            capture_peak: self.peak,
            pages: self.live_pages,
            page_peak: self.page_peak,
        }
    }
}

impl Default for CaptureSlots {
    fn default() -> Self {
        Self::new()
    }
}

/// Kernel-owned frames for one capture.
struct OwnedFrames {
    frames: PageList,
}

impl OwnedFrames {
    /// Empty set (same-process captures).
    const fn empty() -> Self {
        Self {
            frames: PageList::new(),
        }
    }

    /// Allocate `pages` zeroed frames in bounded batches. On failure the partial set is
    /// released by `Drop`.
    fn allocate(pages: u64) -> Result<Self, Errno> {
        let count = usize::try_from(pages).map_err(|_| Errno::ENOMEM)?;
        let mut owned = Self {
            frames: PageList::try_with_capacity(count).map_err(|_| Errno::ENOMEM)?,
        };
        let mut batch = [frame::PhysAddr(0); CAPTURE_BATCH_FRAMES];
        let mut remaining = count;
        let mut batches = 0usize;
        while remaining > 0 {
            let take = remaining.min(CAPTURE_BATCH_FRAMES);
            let Some(slot) = batch.get_mut(..take) else {
                return Err(Errno::ENOMEM);
            };
            let allocated = frame::alloc_zeroed_batch(slot);
            for physical in slot.iter().take(allocated) {
                owned.frames.push(PhysAddr(physical.0));
                CAPTURE_FRAMES.fetch_add(1, Ordering::AcqRel);
            }
            batches = batches.saturating_add(1);
            if allocated != take {
                if trace_s896() {
                    crate::kprintln!(
                        "s896: alloc pages={} batches={} frames={} ok=false",
                        pages,
                        batches,
                        allocated
                    );
                }
                return Err(Errno::ENOMEM);
            }
            remaining = remaining.saturating_sub(allocated);
        }
        if trace_s896() {
            crate::kprintln!(
                "s896: alloc pages={} batches={} frames={} ok=true",
                pages,
                batches,
                count
            );
        }
        Ok(owned)
    }

    fn physical(&self, page: u64) -> Option<u64> {
        self.frames
            .get(usize::try_from(page).ok()?)
            .map(PhysAddr::data)
    }

    /// Contiguous page list for a fresh-map transaction.
    fn pages(&self) -> &[PhysAddr] {
        self.frames.as_slice()
    }

    /// Move capture frames into the fail-stop quarantine ledger after a failed removal or
    /// completion. The CAPTURE_FRAMES counter stays elevated as the leak diagnostic; the owned
    /// frame addresses are retained by the ledger and can never return to the allocator.
    fn quarantine(&mut self) {
        let frames = core::mem::take(&mut self.frames);
        table_retire::quarantine_capture_frames(frames);
    }
}

impl Drop for OwnedFrames {
    fn drop(&mut self) {
        let released = self.frames.len();
        let trace = trace_s917();
        let before = if trace {
            frame::release_stats()
        } else {
            (0, 0, 0)
        };
        let mut batch = [frame::PhysAddr(0); CAPTURE_BATCH_FRAMES];
        for chunk in self.frames.as_slice().chunks(CAPTURE_BATCH_FRAMES) {
            for (slot, physical) in batch.iter_mut().zip(chunk.iter()) {
                *slot = frame::PhysAddr(physical.0);
            }
            let taken = chunk.len();
            if let Some(slice) = batch.get(..taken) {
                let result = frame::free_batch(slice);
                if !result.rejected.is_empty() {
                    table_retire::quarantine_rejected_frames(result.rejected);
                }
            }
            CAPTURE_FRAMES.fetch_sub(taken as u64, Ordering::AcqRel);
        }
        self.frames.clear();
        if released > 0 && trace {
            let (batches, _, locks) = frame::release_stats();
            crate::kprintln!(
                "s917: release frames={} locks={} batches={} local-hits={}",
                released,
                locks.saturating_sub(before.2),
                batches.saturating_sub(before.0),
                frame::local_hits()
            );
        }
        if released > 0 && trace_s896() {
            crate::kprintln!("s896: release frames={}", released);
        }
    }
}

/// One live capture.
pub struct Capture {
    slot: Option<usize>,
    /// First page of this capture's range inside `slot`.
    slot_page: usize,
    client: Arc<Process>,
    server: Arc<Process>,
    /// Server-side virtual address of the first requested byte.
    address: u64,
    /// Page-aligned server address of the first captured page.
    base: u64,
    /// Page-aligned client address of the first captured byte.
    client_start: u64,
    /// Offset of the requested range inside the first captured page.
    offset: u64,
    /// Number of requested bytes; copy-back must not touch the rest of the page.
    len: u64,
    pages: u64,
    frames: OwnedFrames,
    /// Client page-table root at create. A new root means exec replaced the address space.
    client_root: u64,
    client_generation: u32,
    /// Direction of the transfer; selects the initial copy and the copy-back.
    direction: Direction,
    /// Original identities for copy-back, each held until retirement, including
    /// repeated mappings. Empty for input-only and same-process transfers.
    pinned: PageList,
    /// Shared mappings can be remapped onto the same pinned physical frame.
    shared_ids: Vec<u64>,
    /// Copy-back is still owed (cleared by completion or cancellation).
    copy_back_pending: bool,
    /// The frames are mapped into the server at `base`.
    mapped: bool,
    /// Output frames belong to a kernel request and copy into heap storage, not a client range.
    kernel: bool,
}

/// The per-capture page lists stay bounded even though they are carried by the request.
///
/// The archived S192 bound is about the process-create frame; a capture value is heap-owned by
/// `PendingRequest`, and this assertion keeps the stack temporary in `create` inside the same
/// envelope instead of letting an inline table grow without limit.
const _: () = assert!(core::mem::size_of::<Capture>() <= 320);

/// True when the client still has the page-table root captured at create.
///
/// A normal `MAP`/`UNMAP`/`PROTECT`, including one from another thread in the shared address
/// space, keeps the root. `exec` installs a new root; exit drops the address space entirely.
fn address_space_matches(captured_root: u64, current_root: Option<u64>) -> bool {
    current_root == Some(captured_root)
}

/// True when a captured page may receive copy-back.
///
/// The captured frame must still be the frame translated at the same client address. Unmapped
/// pages and pages made read-only are skipped; a reused virtual address backed by another frame
/// is skipped as a replaced mapping.
fn page_copy_allowed(original_frame: u64, current_frame: Option<u64>, writable: bool) -> bool {
    writable && current_frame == Some(original_frame)
}

/// Byte range of the requested window inside one captured page.
///
/// Returns `(skip, count)`: the first byte and the number of bytes to copy back into that page.
/// A capture of `len` bytes that starts at `offset` in the first page must never write the page
/// bytes outside `[offset, offset + len)`; the server did not produce them and the frame's tail
/// is a kernel-zeroed copy. `None` means the page holds no requested byte.
fn copy_window(page: u64, offset: u64, len: u64) -> Option<(usize, usize)> {
    let page_start = page.checked_mul(PAGE)?;
    let page_end = page_start.checked_add(PAGE)?;
    let begin = offset.max(page_start);
    let end = offset.checked_add(len)?.min(page_end);
    if end <= begin {
        return None;
    }
    let skip = usize::try_from(begin.checked_sub(page_start)?).ok()?;
    let count = usize::try_from(end.checked_sub(begin)?).ok()?;
    Some((skip, count))
}

/// Bytes of a capture the client may receive when the request completes.
///
/// A failed request delivers no buffer bytes (the client sees only the errno), and a successful
/// reply may deliver at most the validated result prefix. A result larger than the requested
/// window is a protocol violation and fails closed instead of writing an arbitrary prefix.
fn copyback_len(status: i32, result: u64, requested: u64) -> u64 {
    if status != 0 || result > requested {
        return 0;
    }
    result
}

impl Capture {
    /// Whether this capture carries a kernel-only output buffer.
    pub fn kernel_output(&self) -> bool {
        self.kernel
    }

    /// Copy the validated output prefix into heap storage for an internal kernel read.
    pub fn copy_back_kernel(
        &mut self,
        status: i32,
        result_len: u64,
        mut out: Vec<u8>,
    ) -> Option<Vec<u8>> {
        if !self.kernel || !self.copy_back_pending {
            return None;
        }
        self.copy_back_pending = false;
        let len = copyback_len(status, result_len, self.len);
        let length = usize::try_from(len).ok()?;
        out.truncate(length);
        let mut written = 0usize;
        let mut page = 0u64;
        while page < self.pages {
            let Some((skip, count)) = copy_window(page, 0, len) else {
                page = page.saturating_add(1);
                continue;
            };
            let source = self
                .frames
                .physical(page)
                .and_then(|value| non_null(frame::phys_to_virt(frame::PhysAddr(value))))?;
            let end = written.checked_add(count)?;
            let target = out.get_mut(written..end)?;
            // SAFETY: the source is a live kernel-owned capture frame and `count` stays inside
            // both that frame and the bounded output vector.
            unsafe {
                core::ptr::copy_nonoverlapping(source.add(skip), target.as_mut_ptr(), count);
            }
            written = end;
            page = page.saturating_add(1);
        }
        (written == length).then_some(out)
    }

    /// Server-side virtual address of the first requested byte.
    pub fn address(&self) -> u64 {
        self.address
    }

    /// Capture-window slot held by this capture, or `None` for a same-process capture.
    pub fn slot_index(&self) -> Option<usize> {
        self.slot
    }

    /// Copy the validated result prefix back into the client range when it is still the same
    /// mapping.
    ///
    /// `status` and `result_len` are the terminal reply values validated by the router. A failed
    /// reply copies nothing, a successful reply copies exactly `result_len` bytes (bounded by the
    /// requested window), and the unused destination tail keeps the client's bytes. Pages the
    /// client unmapped or remapped during the request are skipped; the server always wrote to its
    /// own frames, so a skipped page never receives bytes from another mapping.
    pub fn copy_back(&mut self, status: i32, result_len: u64) {
        if !self.direction.copies_back() || !self.copy_back_pending || self.pages == 0 {
            self.copy_back_pending = false;
            return;
        }
        self.copy_back_pending = false;
        let len = copyback_len(status, result_len, self.len);
        if len == 0 {
            return;
        }
        let trace = crate::ipc::trace_k147() && K147_COPYBACK.fetch_add(1, Ordering::Relaxed) < 64;
        let trace_start = if trace { crate::time::now_ns() } else { 0 };
        let mut space = self.client.address_space.lock();
        let Some(space) = space.as_mut() else {
            return;
        };
        if !address_space_matches(self.client_root, Some(space.root().0)) {
            // Exec installed a new page-table root after the capture started; never copy into
            // the replacement image. Ordinary MAP/UNMAP/PROTECT on another thread keeps the same
            // root and is handled per page below.
            if trace_s125() {
                crate::kprintln!(
                    "s125: copy_back root changed captured={:#x} current={:#x} generation={}",
                    self.client_root,
                    space.root().0,
                    space.generation()
                );
            }
            return;
        }
        let mappings_changed = space.generation() as u32 != self.client_generation;
        let Ok((vmas, objects, mut mapper)) = space.user_mappings() else {
            return;
        };
        let mut page = 0u64;
        while page < self.pages {
            let Some((skip, count)) = copy_window(page, self.offset, len) else {
                page = page.saturating_add(1);
                continue;
            };
            let Some(virt) =
                VirtAddr::new(self.client_start.saturating_add(page.saturating_mul(PAGE)))
            else {
                break;
            };
            if !vmas
                .find(virt.data())
                .is_some_and(|vma| vma.prot() & prot::WRITE as u8 != 0)
                || mappings_changed
                    && ObjectMapping::shared_id_at(objects, virt.data())
                        != self.shared_ids.get(page as usize).copied().unwrap_or(0)
            {
                page = page.saturating_add(1);
                continue;
            }
            let Some((physical, flags, _)) = mapper.translate(virt) else {
                page = page.saturating_add(1);
                continue;
            };
            let Some(original) = self.pinned.get(usize::try_from(page).unwrap_or(usize::MAX))
            else {
                page = page.saturating_add(1);
                continue;
            };
            if !flags.is_user()
                || !page_copy_allowed(original.0, Some(physical.0), flags.is_writable())
            {
                // The page was unmapped, made read-only, or remapped to another frame.
                page = page.saturating_add(1);
                continue;
            }
            let Some(source) = self
                .frames
                .physical(page)
                .and_then(|value| non_null(frame::phys_to_virt(frame::PhysAddr(value))))
            else {
                page = page.saturating_add(1);
                continue;
            };
            let Some(destination) = non_null(frame::phys_to_virt(frame::PhysAddr(physical.0)))
            else {
                page = page.saturating_add(1);
                continue;
            };
            // SAFETY: both pointers refer to whole 4 KiB frames; the source is a live
            // kernel-owned capture frame and the destination is the client's current frame of
            // the original mapping. Only the validated result prefix is written back, so a
            // short capture never clobbers the client's neighbouring bytes or tail.
            unsafe {
                core::ptr::copy_nonoverlapping(source.add(skip), destination.add(skip), count);
            }
            page = page.saturating_add(1);
        }
        if trace {
            crate::kprintln!(
                "k147 copyback pages={} total={}",
                self.pages,
                crate::time::now_ns().saturating_sub(trace_start)
            );
        }
    }

    /// A cancelled client no longer wants the data; keep the mapping for the server but never
    /// copy back into the dead client's address space.
    pub fn cancel_copy_back(&mut self) {
        self.copy_back_pending = false;
    }
}

/// True when the S125 capture-pool diagnostics are enabled.
pub(crate) fn trace_s125() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s125-capturecheck")
}

/// True when the S40 capture diagnostics are enabled.
fn trace_s40() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s40-teardowncheck")
}

/// True when the S896 batch-allocation diagnostics are enabled.
fn trace_s896() -> bool {
    crate::memory::paging::cmdline()
        .split_ascii_whitespace()
        .any(|token| token == "s896-capturecheck")
}

/// True when the S917 heap/frame-release diagnostics are enabled.
fn trace_s917() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s917-heapcheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// True when the S907 capture lifecycle diagnostics are enabled.
///
/// The first call parses the command line once; every later capture pays one cached atomic load,
/// so the diagnostic never adds a command-line scan to the hot path.
fn trace_s907() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let enabled = crate::memory::paging::cmdline()
                .split_ascii_whitespace()
                .any(|token| token == "s907-capturecheck");
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

/// Stable direction label for the S907 diagnostic.
const fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Input => "input",
        Direction::Output => "output",
        Direction::InOut => "inout",
    }
}

/// Kernel heap objects currently in use, or zero before the heap is initialised.
fn heap_in_use() -> u64 {
    crate::memory::heap::kmem_counters()
        .map(|(_, _, in_use)| in_use)
        .unwrap_or(0)
}

/// Remote TLB notifications delivered since boot.
///
/// x86-64 counts the targeted CPUs; aarch64 counts the SGIs sent to them. Both are the remote
/// side of the shootdown, never the local invalidation.
fn remote_notifications() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        crate::sched::smp::shootdown::target_count()
    }
    #[cfg(target_arch = "aarch64")]
    {
        crate::sched::smp::shootdown::ipi_count()
    }
}

/// Outcome of the capture mapping's bound removal and architectural completion.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CaptureRemovalOutcome {
    pub(crate) root: u64,
    pub(crate) unmap: raven_rmm::UnmapRange,
    pub(crate) removed: bool,
    pub(crate) completed: bool,
}

impl CaptureRemovalOutcome {
    /// Data frames may be recycled only when both the removal and its completion succeeded.
    pub(crate) const fn releasable(self) -> bool {
        self.removed && self.completed
    }
}

/// Bound capture mapping removal held across the address-space lock boundary.
///
/// The owner is created before the first detach and carries the retained root lease. The mapper
/// runs under the server address-space lock; completion runs after that lock is dropped. A
/// partial range failure abandons the owner into quarantine and still forces a root-scoped range
/// invalidation, but never releases the detached prefix.
pub(crate) struct CaptureRemoval {
    root: u64,
    base: u64,
    size: u64,
    unmap: raven_rmm::UnmapRange,
    owner: Option<table_retire::RemovalOwner>,
    removed: bool,
}

impl CaptureRemoval {
    pub(crate) fn begin(
        space: Option<&mut crate::memory::aspace::AddressSpace>,
        base: u64,
        pages: u64,
    ) -> Self {
        let mut removal = Self {
            root: 0,
            base,
            size: pages.saturating_mul(PAGE),
            unmap: raven_rmm::UnmapRange::default(),
            owner: None,
            removed: false,
        };
        let Some(space) = space else {
            return removal;
        };
        removal.root = space.root().0;
        let Some(mut owner) = table_retire::RemovalOwner::begin(space, base, removal.size) else {
            return removal;
        };
        let mut removed = false;
        if let Some(virt) = VirtAddr::new(base)
            && let Ok(result) = owner.unmap_range(space, virt, removal.size)
        {
            removal.unmap = result;
            removed = true;
        }
        removal.owner = Some(owner);
        removal.removed = removed;
        removal
    }

    pub(crate) fn finish(mut self) -> CaptureRemovalOutcome {
        let mut outcome = CaptureRemovalOutcome {
            root: self.root,
            unmap: self.unmap,
            removed: self.removed,
            completed: false,
        };
        let Some(owner) = self.owner.take() else {
            return outcome;
        };
        if self.removed {
            match owner.seal() {
                Some(pending) => match pending.complete() {
                    table_retire::TableCompletion::Released(confirmed) => {
                        let _ = confirmed.release();
                        outcome.completed = true;
                    }
                    table_retire::TableCompletion::Failed(quarantined) => {
                        drop(quarantined);
                    }
                },
                None => {
                    outcome.removed = false;
                }
            }
        } else {
            // Partial removal failed: retain the detached prefix in quarantine, still
            // perform the range invalidation for safety, and never release the tables.
            let quarantined = owner.abandon();
            let _ =
                crate::sched::smp::shootdown::flush_range_for_root(self.root, self.base, self.size);
            drop(quarantined);
        }
        outcome
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let trace = crate::ipc::trace_k147() && K147_DROP.fetch_add(1, Ordering::Relaxed) < 64;
        let trace_start = if trace { crate::time::now_ns() } else { 0 };
        let diagnose = trace_s907();
        let targets_before = if diagnose { remote_notifications() } else { 0 };
        let removal = if self.mapped && self.pages > 0 {
            let mut space = self.server.address_space.lock();
            CaptureRemoval::begin(
                space
                    .as_mut()
                    .map(crate::memory::uspace::UserAddressSpace::aspace_mut),
                self.base,
                self.pages,
            )
        } else {
            CaptureRemoval::begin(None, 0, 0)
        };
        let trace_unmap = if trace { crate::time::now_ns() } else { 0 };
        if self.mapped && self.pages > 0 {
            let outcome = removal.finish();
            let server_root = outcome.root;
            if !outcome.releasable() {
                if trace_s40() {
                    crate::kprintln!(
                        "s40: capture drop leak slot={:?} base={:#x} pages={} released={}",
                        self.slot,
                        self.base,
                        self.pages,
                        outcome.removed
                    );
                }
                // A stale translation may still reach these frames; quarantine them so neither
                // the allocator nor a dropped result can recycle them.
                self.frames.quarantine();
            }
            if diagnose {
                let targets = remote_notifications().saturating_sub(targets_before);
                crate::kprintln!(
                    "s907: drop dir={} pages={} root={:#x} targets={} removed={} page_inv={} range_inv={} frames={}",
                    direction_name(self.direction),
                    self.pages,
                    server_root,
                    targets,
                    outcome.unmap.leaves,
                    outcome.unmap.publications.pages,
                    outcome.unmap.publications.ranges,
                    self.pages
                );
            }
        }
        let trace_flush = if trace { crate::time::now_ns() } else { 0 };
        if let Some(slot) = self.slot.take() {
            self.server.capture_slots.lock().release(SlotRange {
                slot,
                page: self.slot_page,
                pages: self.pages,
            });
        }
        if !self.pinned.is_empty() {
            let batch = frame::unpin_frames(self.pinned.as_mut_slice());
            self.pinned.clear();
            if trace_s928() {
                crate::kprintln!(
                    "s928: capture-unpin client={} dir={} pages={} pin-holds=0 pin-releases={} pin-lookups={} pin-compares={} pin-locks={} pin-freed={}",
                    self.client.id,
                    direction_name(self.direction),
                    self.pages,
                    batch.releases,
                    batch.lookups,
                    batch.compares,
                    batch.locks,
                    batch.freed
                );
            }
        }
        if trace {
            let trace_end = crate::time::now_ns();
            crate::kprintln!(
                "k147 cap drop pages={} unmap={} flush={} total={}",
                self.pages,
                trace_unmap.saturating_sub(trace_start),
                trace_flush.saturating_sub(trace_unmap),
                trace_end.saturating_sub(trace_start)
            );
        }
    }
}

fn non_null(pointer: *mut u8) -> Option<*mut u8> {
    if pointer.is_null() {
        None
    } else {
        Some(pointer)
    }
}

/// Map `client_addr..client_addr + len` into `server`.
///
/// `direction` selects what the kernel transfers: an [`Direction::Input`] capture starts from the
/// requested client bytes, an [`Direction::Output`] capture starts zeroed and gives the server no
/// access to the client's preexisting bytes, and an [`Direction::InOut`] capture does both. The
/// copy-back is bounded by the validated result length and only runs while the client mapping is
/// still the same instance.
pub fn create(
    client: &Arc<Process>,
    server: &Arc<Process>,
    client_addr: u64,
    len: u64,
    direction: Direction,
) -> Result<Capture, Errno> {
    if len == 0 {
        return Err(Errno::EINVAL);
    }
    if len > MAX_TRANSFER {
        return Err(Errno::E2BIG);
    }
    let slice = raven_usercopy::UserSlice::new(client_addr, len)?;
    if Arc::ptr_eq(client, server) {
        if direction == Direction::InOut {
            crate::process::prepare_user_buffer(slice, false)?;
        }
        crate::process::prepare_user_buffer(slice, direction.copies_back())?;
        return Ok(Capture {
            slot: None,
            slot_page: 0,
            client: Arc::clone(client),
            server: Arc::clone(server),
            address: client_addr,
            base: 0,
            client_start: 0,
            offset: 0,
            len: 0,
            pages: 0,
            frames: OwnedFrames::empty(),
            client_root: 0,
            client_generation: 0,
            // The same-process capture is a direct view of the caller's buffer: both sides see
            // the same bytes, so it is the one capture that is genuinely in-out.
            direction: Direction::InOut,
            pinned: PageList::new(),
            shared_ids: Vec::new(),
            copy_back_pending: false,
            mapped: false,
            kernel: false,
        });
    }

    let trace = crate::ipc::trace_k147() && K147_CREATE.fetch_add(1, Ordering::Relaxed) < 64;
    let trace_start = if trace { crate::time::now_ns() } else { 0 };
    let start = client_addr & !(PAGE - 1);
    let offset = client_addr.saturating_sub(start);
    let span = offset
        .checked_add(len)
        .and_then(|value| value.checked_add(PAGE - 1))
        .map(|value| value & !(PAGE - 1))
        .ok_or(Errno::EINVAL)?;
    let pages = span / PAGE;
    if pages == 0 || pages.saturating_mul(PAGE) > capture_window::SLOT_SIZE {
        return Err(Errno::E2BIG);
    }
    if direction == Direction::InOut {
        crate::process::prepare_user_buffer(slice, false)?;
    }
    crate::process::prepare_user_buffer(slice, direction.copies_back())?;

    // Allocate before taking the client address-space lock: the frame allocator must never run
    // under that lock.
    let diagnose = trace_s907();
    let heap_before = if diagnose { heap_in_use() } else { 0 };
    let frames = OwnedFrames::allocate(pages)?;
    let mut pinned = if direction.copies_back() {
        PageList::try_with_capacity(usize::try_from(pages).map_err(|_| Errno::ENOMEM)?)
            .map_err(|_| Errno::ENOMEM)?
    } else {
        PageList::new()
    };
    let mut shared_ids = Vec::new();
    let end = start.checked_add(span).ok_or(Errno::EFAULT)?;
    if direction.copies_back()
        && client
            .address_space
            .lock()
            .as_ref()
            .is_some_and(|space| space.has_shared_mapping(start, end))
    {
        shared_ids
            .try_reserve_exact(pages as usize)
            .map_err(|_| Errno::ENOMEM)?;
        shared_ids.resize(pages as usize, 0);
    }
    let client_root;
    let client_generation;
    let mut pin_batch = None;
    {
        let mut client_space = client.address_space.lock();
        let Some(address_space) = client_space.as_mut() else {
            return Err(Errno::ESRCH);
        };
        if !address_space.vmas().is_fully_mapped(start, span) {
            return Err(Errno::EFAULT);
        }
        let mut page = 0u64;
        while page < pages {
            let address = start.saturating_add(page.saturating_mul(PAGE));
            let Some(vma) = address_space.vmas().find(address) else {
                return Err(Errno::EFAULT);
            };
            if direction.copies_in() && vma.prot() & (prot::READ as u8) == 0 {
                return Err(Errno::EFAULT);
            }
            if direction.copies_back() && vma.prot() & (prot::WRITE as u8) == 0 {
                return Err(Errno::EFAULT);
            }
            page = page.saturating_add(1);
        }
        client_root = address_space.root().0;
        client_generation = address_space.generation() as u32;
        let (_, objects, mut mapper) = address_space.user_mappings().map_err(map_errno)?;
        page = 0;
        while page < pages {
            let address = start.saturating_add(page.saturating_mul(PAGE));
            let virt = VirtAddr::new(address).ok_or(Errno::EINVAL)?;
            let Some((frame, flags, _)) = mapper.translate(virt) else {
                return Err(Errno::EFAULT);
            };
            if !flags.is_user() || direction.copies_back() && !flags.is_writable() {
                return Err(Errno::EFAULT);
            }
            if direction.copies_back() {
                let id = ObjectMapping::shared_id_at(objects, address);
                if let Some(slot) = shared_ids.get_mut(page as usize) {
                    *slot = id;
                } else if id != 0 {
                    // A concurrent remap installed a shared object after sizing the pin table.
                    return Err(Errno::EFAULT);
                }
                pinned.push(frame);
            }
            // The address-space lock protects this translation. Nothing has
            // been published; later faults discard the private snapshot.
            if direction.copies_in() {
                let (skip, count) = copy_window(page, offset, len).ok_or(Errno::EFAULT)?;
                let source =
                    non_null(frame::phys_to_virt(frame::PhysAddr(frame.0))).ok_or(Errno::EFAULT)?;
                let Some(destination) = frames
                    .physical(page)
                    .and_then(|value| non_null(frame::phys_to_virt(frame::PhysAddr(value))))
                else {
                    return Err(Errno::EFAULT);
                };
                // SAFETY: both pointers refer to whole 4 KiB frames; the source is the client's
                // mapped page and the destination is a live kernel-owned capture frame. Only the
                // bytes inside the requested range are copied, so the frame's remaining bytes
                // stay at their allocation-time zero.
                unsafe {
                    core::ptr::copy_nonoverlapping(source.add(skip), destination.add(skip), count);
                }
            }
            page = page.saturating_add(1);
        }
        // Pin only after all fallible translations and copies, still under
        // the client lock. From here Capture::drop owns every successful pin.
        if direction.copies_back() {
            pin_batch = Some(frame::pin_frames(pinned.as_slice()).ok_or(Errno::EFAULT)?);
        }
    }
    if let Some(batch) = pin_batch
        && trace_s928()
    {
        crate::kprintln!(
            "s928: capture-pin client={} dir={} pages={} pin-holds={} pin-releases=0 pin-lookups={} pin-compares={} pin-locks={} pin-freed=0",
            client.id,
            direction_name(direction),
            pages,
            batch.holds,
            batch.lookups,
            batch.compares,
            batch.locks
        );
    }
    let trace_copy = if trace { crate::time::now_ns() } else { 0 };

    // Build the capture before mapping it so every later failure path releases the pins, the
    // frames and the slot exactly once through `Drop`.
    let mut capture = Capture {
        slot: None,
        slot_page: 0,
        client: Arc::clone(client),
        server: Arc::clone(server),
        address: 0,
        base: 0,
        client_start: start,
        offset,
        len,
        pages,
        frames,
        client_root,
        client_generation,
        direction,
        pinned,
        shared_ids,
        copy_back_pending: direction.copies_back(),
        mapped: false,
        kernel: false,
    };

    let allocation = match server.capture_slots.lock().acquire(pages) {
        Some(allocation) => allocation,
        None => {
            if trace_s40() {
                crate::kprintln!("s40: capture no slot pages={pages}");
            }
            if trace_s125() {
                let stats = slot_stats();
                let pool = server.capture_slots.lock().stats();
                crate::kprintln!(
                    "s125: capture no slot server={}:{} pages={} used={} server_peak={} pages_used={} server_page_peak={} active={} global_peak={} page_active={} page_peak={} acquires={} releases={}",
                    server.path,
                    server.id,
                    pages,
                    pool.captures,
                    pool.capture_peak,
                    pool.pages,
                    pool.page_peak,
                    stats.active,
                    stats.peak,
                    stats.pages,
                    stats.page_peak,
                    stats.acquires,
                    stats.releases
                );
            }
            return Err(Errno::ENOMEM);
        }
    };
    capture.slot = Some(allocation.slot);
    capture.slot_page = allocation.page;
    let trace_slot = if trace { crate::time::now_ns() } else { 0 };
    let base = capture_window::BASE
        .saturating_add((allocation.slot as u64).saturating_mul(capture_window::SLOT_SIZE))
        .saturating_add((allocation.page as u64).saturating_mul(PAGE));
    capture.base = base;
    capture.address = base.saturating_add(offset);
    let flags = if direction.copies_back() {
        PageFlags::user_rw()
    } else {
        PageFlags::user_ro()
    };

    let (mapped_leaves, mapped_publications) = {
        let mut server_space = server.address_space.lock();
        let Some(address_space) = server_space.as_mut() else {
            return Err(Errno::ESRCH);
        };
        let mut mapper = match address_space.mapper() {
            Ok(mapper) => mapper,
            Err(error) => return Err(map_errno(error)),
        };
        let Some(virt) = VirtAddr::new(base) else {
            return Err(Errno::EINVAL);
        };
        // The slot allocator handed out a range that no live capture owns, so every leaf is
        // fresh. One transaction installs them and publishes one range invalidation; on failure
        // `map_fresh_pages_counted` proves its installed prefix removed, except for an incomplete
        // rollback where the capture remains mapped and Drop must contain it.
        match mapper.map_fresh_pages_counted(virt, capture.frames.pages(), flags) {
            Ok(mapped) => (mapped.leaves, mapped.publications),
            Err(error) => {
                if error == MapError::RollbackIncomplete {
                    capture.mapped = true;
                }
                if trace_s40() {
                    crate::kprintln!(
                        "s40: capture map failed slot={} base={:#x} error={:?}",
                        allocation.slot,
                        base,
                        error
                    );
                }
                return Err(map_errno(error));
            }
        }
    };
    capture.mapped = true;
    let trace_map = if trace { crate::time::now_ns() } else { 0 };
    if diagnose {
        crate::kprintln!(
            "s907: create dir={} pages={} frames={} heap={} fresh={} page_inv={} range_inv={}",
            direction_name(direction),
            pages,
            pages,
            heap_in_use().saturating_sub(heap_before),
            mapped_leaves,
            mapped_publications.pages,
            mapped_publications.ranges
        );
    }
    if trace {
        crate::kprintln!(
            "k147 cap create pages={} copy={} slot={} map={} total={}",
            pages,
            trace_copy.saturating_sub(trace_start),
            trace_slot.saturating_sub(trace_copy),
            trace_map.saturating_sub(trace_slot),
            trace_map.saturating_sub(trace_start)
        );
    }
    Ok(capture)
}

/// Map kernel-owned output frames into `server` for an internal kernel read.
///
/// No client range is copied in or pinned: the server writes only these fresh frames and the
/// validated result is copied into a kernel buffer when the request completes.
pub fn create_kernel(
    client: &Arc<Process>,
    server: &Arc<Process>,
    len: u64,
) -> Result<Capture, Errno> {
    if len == 0 || len > MAX_TRANSFER {
        return Err(Errno::E2BIG);
    }
    let span = len
        .checked_add(PAGE - 1)
        .map(|value| value & !(PAGE - 1))
        .ok_or(Errno::EINVAL)?;
    let pages = span / PAGE;
    if pages == 0 || pages.saturating_mul(PAGE) > capture_window::SLOT_SIZE {
        return Err(Errno::E2BIG);
    }
    let frames = OwnedFrames::allocate(pages)?;
    let mut capture = Capture {
        slot: None,
        slot_page: 0,
        client: Arc::clone(client),
        server: Arc::clone(server),
        address: 0,
        base: 0,
        client_start: 0,
        offset: 0,
        len,
        pages,
        frames,
        client_root: 0,
        client_generation: 0,
        direction: Direction::Output,
        pinned: PageList::new(),
        shared_ids: Vec::new(),
        copy_back_pending: true,
        mapped: false,
        kernel: true,
    };
    let allocation = server
        .capture_slots
        .lock()
        .acquire(pages)
        .ok_or(Errno::ENOMEM)?;
    capture.slot = Some(allocation.slot);
    capture.slot_page = allocation.page;
    let base = capture_window::BASE
        .saturating_add((allocation.slot as u64).saturating_mul(capture_window::SLOT_SIZE))
        .saturating_add((allocation.page as u64).saturating_mul(PAGE));
    capture.base = base;
    capture.address = base;
    let flags = PageFlags::user_rw();
    {
        let mut server_space = server.address_space.lock();
        let address_space = server_space.as_mut().ok_or(Errno::ESRCH)?;
        let mut mapper = address_space.mapper().map_err(map_errno)?;
        let virt = VirtAddr::new(base).ok_or(Errno::EINVAL)?;
        if let Err(error) = mapper.map_fresh_pages_counted(virt, capture.frames.pages(), flags) {
            if error == MapError::RollbackIncomplete {
                capture.mapped = true;
            }
            return Err(map_errno(error));
        }
    }
    capture.mapped = true;
    Ok(capture)
}

fn map_errno(error: MapError) -> Errno {
    match error {
        MapError::OutOfFrames => Errno::ENOMEM,
        MapError::NotCanonical | MapError::Misaligned => Errno::EINVAL,
        MapError::UnreadableTable | MapError::RollbackIncomplete => Errno::EIO,
        _ => Errno::ENOMEM,
    }
}

const _: () = {
    assert!(capture_window::SLOT_SIZE == 4 * 1024 * 1024);
    assert!(capture_window::SLOTS > 0);
    assert!(capture_window::BASE < capture_user_end());
};

/// One past the highest user address on the running target.
const fn capture_user_end() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        raven_abi::layout::x86_64::USER_END
    }
    #[cfg(target_arch = "aarch64")]
    {
        raven_abi::layout::aarch64::USER_END
    }
}

#[cfg(test)]
#[path = "capture_ut.rs"]
mod tests;
