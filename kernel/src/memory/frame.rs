// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Global physical frame allocator: the `raven-frames` buddy over the validated memory map.
//!
//! The buddy (A5a) manages the power-of-two range starting at the lowest usable frame; every
//! non-usable range from the boot map (kernel, loader, MMIO, ACPI, firmware) and every hole is
//! reserved. The per-CPU frame magazines (A5b) sit in front of it, indexed by the S75 CPU id, with
//! `frames_percpu=off` disabling them for debugging. The heap (`raven-kmem`) is independent and
//! never uses this path.
//!
//! The buddy's fixed descriptor storage is `MAX_BLOCKS` order-0 blocks; the kernel caps the
//! managed span there (512 MiB) and reports the honest managed total. Growing the cap is a
//! storage-size change, not an allocator change.

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::kprintln;
use crate::log::SpinMutex;
use raven_bootinfo::{MemoryKind, MemoryRegion};
use raven_rmm::PhysAddr as PagePhysAddr;
use spin::Mutex;

#[path = "../../../crates/raven-frames/src/buddy.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod buddy;
#[path = "../../../crates/raven-frames/src/cache.rs"]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
mod cache;

use buddy::{Block, BuddyAllocator, FrameState, NoPager};
use cache::FrameCache;

/// Per-CPU magazine statistics.
pub use cache::CpuFrameStats;

/// Physical page size.
pub const PAGE_SIZE: u64 = 4096;
/// Frames below this physical address are never allocatable (low-memory rule).
const LOW_MEMORY_END: u64 = 0x10_0000;

/// Number of buddy orders; the top order is `ORDERS - 1`.
const ORDERS: usize = 18;
/// Maximum managed order-0 blocks (512 MiB). The inline descriptor array is ~1 MiB.
const MAX_BLOCKS: usize = 1 << 17;
/// Per-CPU magazines: one cache per possible CPU.
const NCPUS: usize = crate::sched::smp::MAX_CPUS;
/// Frames each CPU's cache holds.
const CACHE_CAP: usize = 64;
/// Frames in each CPU's remote-free queue.
const REMOTE_CAP: usize = 32;
/// Refill when a cache drops below this many frames.
const LOW_WATERMARK: usize = 16;
/// Drain when a cache grows above this many frames.
const HIGH_WATERMARK: usize = 48;
/// Frames pulled from the buddy per refill.
const REFILL_BATCH: usize = 32;
/// Frames pushed to the buddy per drain.
pub(crate) const DRAIN_BATCH: usize = 32;
static RECLAIM: AtomicBool = AtomicBool::new(false);

/// Refills signal pressure, but may be under VM, heap or scheduler locks.
/// Only perform a scan on a shallow stack with the allocation locks gone.
#[inline]
pub(crate) fn reclaim_requested() -> bool {
    RECLAIM.load(Ordering::Relaxed)
}

pub(crate) fn request_reclaim() {
    RECLAIM.store(true, Ordering::Release);
}

pub(crate) fn reclaim_target() -> Option<(u64, u64)> {
    if !RECLAIM.swap(false, Ordering::AcqRel) {
        return None;
    }
    let snapshot = stats();
    let available = snapshot.total_bytes.saturating_sub(snapshot.reserved_bytes) / PAGE_SIZE;
    let (_, target) =
        raven_pager::residency::watermarks(available, crate::sched::smp::online_cpus());
    let free = snapshot.free_bytes / PAGE_SIZE;
    (free < target).then_some((free, target))
}
/// Frames in one CPU's local allocation magazine.
const LOCAL_CAP: usize = 16;

/// A per-CPU allocation magazine that a hit serves without the global allocator lock.
struct LocalCache {
    frames: [u64; LOCAL_CAP],
    len: usize,
    hits: u64,
    misses: u64,
    refills: u64,
}

/// Speculative fills may not consume the allocator's low-water reserve.
pub(crate) fn can_read_ahead() -> bool {
    if reclaim_requested() {
        return false;
    }
    ALLOCATOR.lock().as_ref().is_some_and(|state| {
        state.buddy.free_frames()
            > state
                .free_minimum()
                .saturating_add(u64::from(raven_pager::managed::MAX_FILL_PAGES))
    })
}

impl LocalCache {
    const fn new() -> Self {
        Self {
            frames: [0; LOCAL_CAP],
            len: 0,
            hits: 0,
            misses: 0,
            refills: 0,
        }
    }

    fn push(&mut self, frame: u64) -> bool {
        if self.len == LOCAL_CAP {
            return false;
        }
        let Some(slot) = self.frames.get_mut(self.len) else {
            return false;
        };
        *slot = frame;
        self.len = self.len.saturating_add(1);
        true
    }

    fn pop(&mut self) -> Option<u64> {
        if self.len == 0 {
            return None;
        }
        self.len = self.len.saturating_sub(1);
        self.frames.get(self.len).copied()
    }
}

/// Local magazines, one per possible CPU. The allocator lock is taken only by a refill.
static LOCAL: [SpinMutex<LocalCache>; NCPUS] = [const { SpinMutex::new(LocalCache::new()) }; NCPUS];

type Buddy<'a> = BuddyAllocator<'a, ORDERS, NoPager>;
type Cache = FrameCache<NCPUS, CACHE_CAP, REMOTE_CAP>;

/// Order-0 descriptor storage for the buddy. Kept in `.bss` so the allocator construction never
/// puts a megabyte-sized array on the 8 MiB boot stack.
static mut FRAME_BLOCKS: [Block; MAX_BLOCKS] = [Block::zeroed(); MAX_BLOCKS];

/// A physical address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhysAddr(pub u64);

/// Summary returned by [`stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Managed physical bytes.
    pub total_bytes: u64,
    /// Currently free physical bytes (buddy free plus per-CPU cached frames).
    pub free_bytes: u64,
    /// Physical bytes held in the per-CPU caches.
    pub cached_bytes: u64,
    /// Physical bytes reserved from the boot map.
    pub reserved_bytes: u64,
    /// Physical bytes currently handed out to callers.
    pub allocated_bytes: u64,
    /// Number of Usable regions in the map.
    pub regions: u64,
    /// Whether the per-CPU magazines are enabled.
    pub percpu: bool,
}

/// Why the frame allocator could not be initialised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameInitError {
    /// The memory map is empty.
    EmptyMap,
    /// No Usable region above 1 MiB is large enough.
    NoUsableRegion,
    /// Sizes or addresses overflow.
    Overflow,
    /// The HHDM base is invalid.
    BadHhdm,
}

impl fmt::Display for FrameInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameInitError::EmptyMap => f.write_str("memory map is empty"),
            FrameInitError::NoUsableRegion => {
                f.write_str("no usable region for the frame allocator")
            }
            FrameInitError::Overflow => f.write_str("frame-allocator size overflow"),
            FrameInitError::BadHhdm => f.write_str("invalid HHDM base"),
        }
    }
}

/// Why a frame could not be freed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreeError {
    /// The frame is outside the allocator's base/count range.
    OutOfRange,
    /// The frame was already free.
    DoubleFree,
}

struct State {
    buddy: Buddy<'static>,
    cache: Cache,
    percpu: bool,
    usable_regions: u64,
}

static ALLOCATOR: SpinMutex<Option<State>> = SpinMutex::new(None);
static HHDM_OFFSET: AtomicU64 = AtomicU64::new(0);
static PERCPU_ENABLED: AtomicBool = AtomicBool::new(true);

/// Batched allocation calls, frames returned, and cycles spent waiting for and holding the
/// allocator lock. These measure the heap's bounded allocation batches, not every caller.
static BATCH_CALLS: AtomicU64 = AtomicU64::new(0);
static BATCH_FRAMES: AtomicU64 = AtomicU64::new(0);
static BATCH_WAIT_CYCLES: AtomicU64 = AtomicU64::new(0);
static BATCH_HOLD_CYCLES: AtomicU64 = AtomicU64::new(0);

/// Frame-release path counters `(batches, frames, global_lock_acquisitions)`.
///
/// A single-frame release is a batch of one, so the S917 release test distinguishes the old
/// per-frame path from the batched capture path by the lock count.
static RELEASE_BATCHES: AtomicU64 = AtomicU64::new(0);
static RELEASE_FRAMES: AtomicU64 = AtomicU64::new(0);
static RELEASE_LOCKS: AtomicU64 = AtomicU64::new(0);

/// Frames served from a local magazine by the bounded batch allocator.
static BATCH_LOCAL_FRAMES: AtomicU64 = AtomicU64::new(0);
/// Times a contiguous allocation returned local magazine frames to the buddy.
static MAGAZINE_DRAINS: AtomicU64 = AtomicU64::new(0);
/// Frames returned to the buddy by those contiguous-allocation drains.
static MAGAZINE_DRAINED: AtomicU64 = AtomicU64::new(0);

/// One pin count bit and its deferred-free flag, indexed by physical frame identity.
const PIN_COUNT_MASK: u16 = 0x7fff;
/// The mapping teardown reached a pinned frame; the last unpin frees it.
const PIN_PENDING_FREE: u16 = 0x8000;

/// Hold and copy-on-write owner counts stored at frame identity.
///
/// The table is indexed by `frame - base`, so a pin, unpin or share lookup is one array access
/// and never scans the other held pages. A pin count of zero means no capture holds the frame;
/// a share count of zero means one address space owns it, and the first share raises it to two.
struct FrameHolds {
    base: u64,
    count: u64,
    pins: [u16; MAX_BLOCKS],
    shares: [u16; MAX_BLOCKS],
}

impl FrameHolds {
    const fn new() -> Self {
        Self {
            base: 0,
            count: 0,
            pins: [0; MAX_BLOCKS],
            shares: [0; MAX_BLOCKS],
        }
    }

    fn index(&self, physical: u64) -> Option<usize> {
        let frame = physical / PAGE_SIZE;
        let offset = frame.checked_sub(self.base)?;
        if offset >= self.count {
            return None;
        }
        usize::try_from(offset).ok()
    }
}

static FRAME_HOLDS: Mutex<FrameHolds> = Mutex::new(FrameHolds::new());

/// Result of one batched pin or unpin transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PinBatch {
    /// Pins taken or dropped by this batch.
    pub holds: u64,
    /// Pins dropped by this batch.
    pub releases: u64,
    /// Frame-identity lookups performed by this batch.
    pub lookups: u64,
    /// Key comparisons performed by this batch (zero for a direct identity lookup).
    pub compares: u64,
    /// Registry lock acquisitions made by this batch.
    pub locks: u64,
    /// Frames actually freed after their last pin released a deferred free.
    pub freed: u64,
}

/// Pin every frame in `frames` with one registry lock acquisition.
///
/// Returns `None` without taking any pin when a frame is outside the managed range or its pin
/// count would exceed [`PIN_COUNT_MASK`]. The caller then maps no capture and the frames stay
/// owned by their address space.
pub fn pin_frames(frames: &[PagePhysAddr]) -> Option<PinBatch> {
    let mut holds = FRAME_HOLDS.lock();
    let mut batch = PinBatch {
        locks: 1,
        ..PinBatch::default()
    };
    for frame in frames {
        let index = holds.index(frame.0)?;
        let entry = holds.pins.get(index).copied()?;
        if entry & PIN_COUNT_MASK == PIN_COUNT_MASK {
            return None;
        }
    }
    let mut applied = 0usize;
    for frame in frames {
        let index = holds.index(frame.0)?;
        batch.lookups = batch.lookups.saturating_add(1);
        let entry = holds.pins.get(index).copied()?;
        let count = entry & PIN_COUNT_MASK;
        let Some(next) = count
            .checked_add(1)
            .filter(|value| *value <= PIN_COUNT_MASK)
        else {
            rollback_pins(&mut holds, frames, applied);
            return None;
        };
        let slot = holds.pins.get_mut(index)?;
        *slot = (entry & PIN_PENDING_FREE) | next;
        batch.holds = batch.holds.saturating_add(1);
        applied = applied.saturating_add(1);
    }
    Some(batch)
}

/// Undo the pins a failed batch already applied, without freeing anything.
fn rollback_pins(holds: &mut FrameHolds, frames: &[PagePhysAddr], applied: usize) {
    for frame in frames.iter().take(applied) {
        let Some(index) = holds.index(frame.0) else {
            continue;
        };
        let Some(entry) = holds.pins.get(index).copied() else {
            continue;
        };
        let count = entry & PIN_COUNT_MASK;
        if count == 0 {
            continue;
        }
        if let Some(slot) = holds.pins.get_mut(index) {
            *slot = (entry & PIN_PENDING_FREE) | count.saturating_sub(1);
        }
    }
}

/// Drop one pin per frame with one registry lock acquisition.
///
/// A frame whose mapping teardown already ran is freed after the lock is released, and only when
/// this batch dropped its last pin. Frames are freed outside the registry lock so the allocator
/// never runs under it. Consumes the identities: compact deferred frees into
/// the already visited prefix, so teardown needs no allocation even under OOM.
pub fn unpin_frames(frames: &mut [PagePhysAddr]) -> PinBatch {
    let mut released = 0;
    let mut batch = PinBatch {
        locks: 1,
        ..PinBatch::default()
    };
    {
        let mut holds = FRAME_HOLDS.lock();
        for pos in 0..frames.len() {
            let Some(&frame) = frames.get(pos) else {
                break;
            };
            let Some(index) = holds.index(frame.0) else {
                continue;
            };
            batch.lookups = batch.lookups.saturating_add(1);
            let Some(entry) = holds.pins.get(index).copied() else {
                continue;
            };
            let count = entry & PIN_COUNT_MASK;
            if count == 0 {
                continue;
            }
            batch.releases = batch.releases.saturating_add(1);
            if count == 1 {
                if let Some(slot) = holds.pins.get_mut(index) {
                    *slot = 0;
                }
                if entry & PIN_PENDING_FREE != 0 {
                    // At most one release per visited position. Swapping
                    // cannot change the unvisited suffix, including aliases.
                    frames.swap(released, pos);
                    released = released.saturating_add(1);
                }
            } else if let Some(slot) = holds.pins.get_mut(index) {
                *slot = (entry & PIN_PENDING_FREE) | count.saturating_sub(1);
            }
        }
    }
    for frame in frames.iter().take(released) {
        if free_frame(PhysAddr(frame.0)).is_ok() {
            batch.freed = batch.freed.saturating_add(1);
        }
    }
    batch
}

/// Record that the frame's mapping is gone and defer the free to the last unpin.
///
/// Returns true when a capture still holds the frame; the caller must leave the frame allocated.
pub fn defer_pinned_free(physical: u64) -> bool {
    let mut holds = FRAME_HOLDS.lock();
    let Some(index) = holds.index(physical) else {
        return false;
    };
    let Some(entry) = holds.pins.get(index).copied() else {
        return false;
    };
    if entry & PIN_COUNT_MASK == 0 {
        return false;
    }
    if let Some(slot) = holds.pins.get_mut(index) {
        *slot = entry | PIN_PENDING_FREE;
    }
    true
}

/// Build the global allocator from `map` and return its initial statistics.
///
/// Calling this again after a successful initialisation returns the current statistics; boot
/// stages that need the allocator early (S06 paging) rely on this idempotent behaviour.
/// Reserve the absolute frame span `[from, to)` in the buddy (helper for `init`).
#[allow(clippy::arithmetic_side_effects)]
fn reserve_span(buddy: &mut Buddy<'static>, from: u64, to: u64) -> Result<(), FrameInitError> {
    if from < to {
        buddy
            .reserve(from, to - from)
            .map_err(|_| FrameInitError::Overflow)?;
    }
    Ok(())
}

#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
pub fn init(hhdm_offset: u64, map: &[MemoryRegion]) -> Result<FrameStats, FrameInitError> {
    if !hhdm_offset.is_multiple_of(PAGE_SIZE) || hhdm_offset == 0 {
        return Err(FrameInitError::BadHhdm);
    }
    if ALLOCATOR.lock().is_some() {
        return Ok(stats());
    }
    if map.is_empty() {
        return Err(FrameInitError::EmptyMap);
    }

    // Only usable RAM is managed. Base the buddy at the lowest usable frame so a platform whose
    // RAM starts well above zero (aarch64 `virt` places RAM at 1 GiB) is not excluded by the
    // descriptor-sized cap, and span the usable interval rounded up to a power of two. The cap
    // only drops the high end of an over-large map; it never excludes the low usable base.
    let lowest_usable_base = map
        .iter()
        .filter(|region| region.kind() == Some(MemoryKind::Usable))
        .map(|region| region.base)
        .min()
        .ok_or(FrameInitError::NoUsableRegion)?;
    let highest_usable_end = map
        .iter()
        .filter(|region| region.kind() == Some(MemoryKind::Usable))
        .filter_map(MemoryRegion::end)
        .max()
        .ok_or(FrameInitError::NoUsableRegion)?;
    let base_frame = lowest_usable_base / PAGE_SIZE;
    let span_frames = highest_usable_end
        .checked_sub(lowest_usable_base)
        .ok_or(FrameInitError::Overflow)?
        / PAGE_SIZE;
    if span_frames == 0 {
        return Err(FrameInitError::EmptyMap);
    }
    let managed_frames = span_frames.next_power_of_two().min(MAX_BLOCKS as u64);
    if managed_frames == 0 {
        return Err(FrameInitError::Overflow);
    }
    let managed_end = base_frame.saturating_add(managed_frames);
    {
        let mut holds = FRAME_HOLDS.lock();
        holds.base = base_frame;
        holds.count = managed_frames;
    }

    // SAFETY: boot is single-threaded and `frame::init` runs once; the storage is borrowed for the
    // kernel's lifetime by the one global allocator.
    let blocks: &'static mut [Block] = unsafe { &mut *core::ptr::addr_of_mut!(FRAME_BLOCKS) };
    let mut buddy = Buddy::with_pager(blocks, base_frame, managed_frames, NoPager)
        .map_err(|_| FrameInitError::Overflow)?;

    // Reserve every frame that is not `Usable`: the non-usable regions themselves and any gap
    // between regions, plus the padding from the last region up to the power-of-two range end.
    let mut reserved_upto = base_frame;
    for region in map {
        let start = (region.base / PAGE_SIZE).max(base_frame).min(managed_end);
        let end = (region.end().unwrap_or(u64::MAX) / PAGE_SIZE).min(managed_end);
        if end <= base_frame {
            continue;
        }
        if start > reserved_upto {
            reserve_span(&mut buddy, reserved_upto, start)?;
        }
        if region.kind() != Some(MemoryKind::Usable) && start < end {
            reserve_span(&mut buddy, start, end)?;
        }
        reserved_upto = reserved_upto.max(end);
        if reserved_upto >= managed_end {
            break;
        }
    }
    if reserved_upto < managed_end {
        reserve_span(&mut buddy, reserved_upto, managed_end)?;
    }
    let initial = buddy.stats();
    kprintln!(
        "frames: base={} count={} free={} reserved={}",
        base_frame,
        managed_frames,
        initial.free,
        initial.reserved
    );

    let percpu = PERCPU_ENABLED.load(Ordering::Acquire);
    let cache = Cache::new(
        NCPUS,
        LOW_WATERMARK,
        HIGH_WATERMARK,
        REFILL_BATCH,
        DRAIN_BATCH,
    );
    let usable_regions = map
        .iter()
        .filter(|region| region.kind() == Some(MemoryKind::Usable))
        .count() as u64;
    HHDM_OFFSET.store(hhdm_offset, Ordering::Release);
    *ALLOCATOR.lock() = Some(State {
        buddy,
        cache,
        percpu,
        usable_regions,
    });
    Ok(stats())
}

/// Enable or disable the per-CPU frame magazines (`frames_percpu=off` disables them).
pub fn set_percpu_enabled(enabled: bool) {
    PERCPU_ENABLED.store(enabled, Ordering::Release);
    // Drain the local allocation magazines first; the lock order everywhere is local -> allocator.
    for magazine in &LOCAL {
        let mut local = magazine.lock();
        let mut state = ALLOCATOR.lock();
        if let Some(state) = state.as_mut() {
            while let Some(frame) = local.pop() {
                let _ = state.buddy.free(frame, 0);
            }
        }
    }
    let mut state = ALLOCATOR.lock();
    if let Some(state) = state.as_mut() {
        // Drain anything already cached so the disabled path starts from the buddy.
        while let Some(frame) = state.cache.pop_any() {
            let _ = state.buddy.free(frame, 0);
        }
        state.percpu = enabled;
    }
}

/// Allocate one frame.
///
/// A local-magazine hit is served without the global allocator lock; a miss refills one bounded
/// batch from the per-CPU cache under that lock (FreeBSD `uma_zalloc_arg`/`cache_alloc_item`).
pub fn alloc_frame() -> Option<PhysAddr> {
    if PERCPU_ENABLED.load(Ordering::Acquire) {
        let cpu = crate::sched::smp::percpu::this_cpu();
        if let Some(magazine) = LOCAL.get(cpu) {
            let mut local = magazine.lock();
            if let Some(number) = local.pop() {
                local.hits = local.hits.saturating_add(1);
                return number.checked_mul(PAGE_SIZE).map(PhysAddr);
            }
            local.misses = local.misses.saturating_add(1);
            let mut state = ALLOCATOR.lock();
            let state = state.as_mut()?;
            if state.percpu {
                let mut filled = 0usize;
                while filled < LOCAL_CAP {
                    match state.cache.alloc(&mut state.buddy, cpu) {
                        Ok(number) => {
                            if !local.push(number) {
                                state.cache.free(&mut state.buddy, cpu, number);
                                break;
                            }
                            filled = filled.saturating_add(1);
                        }
                        Err(_) => break,
                    }
                }
                local.refills = local.refills.saturating_add(1);
                state.note_pressure();
                if let Some(number) = local.pop() {
                    local.hits = local.hits.saturating_add(1);
                    return number.checked_mul(PAGE_SIZE).map(PhysAddr);
                }
                return None;
            }
        }
    }
    let mut state = ALLOCATOR.lock();
    let state = state.as_mut()?;
    let frame = if state.percpu {
        let cpu = crate::sched::smp::percpu::this_cpu();
        state.cache.alloc(&mut state.buddy, cpu).ok()
    } else {
        state.buddy.alloc(0).ok()
    };
    state.note_pressure();
    frame?.checked_mul(PAGE_SIZE).map(PhysAddr)
}

/// Local-magazine counters `(hits, misses, refills, cached_frames)` across all CPUs.
pub fn local_stats() -> (u64, u64, u64, usize) {
    let mut hits = 0u64;
    let mut misses = 0u64;
    let mut refills = 0u64;
    let mut cached = 0usize;
    for magazine in &LOCAL {
        let local = magazine.lock();
        hits = hits.saturating_add(local.hits);
        misses = misses.saturating_add(local.misses);
        refills = refills.saturating_add(local.refills);
        cached = cached.saturating_add(local.len);
    }
    (hits, misses, refills, cached)
}

/// Local-magazine allocation hits since boot.
pub fn local_hits() -> u64 {
    local_stats().0
}

/// Cycles from the boot-stable counter; used only to measure the batch lock window.
#[cfg(target_arch = "x86_64")]
fn read_cycles() -> u64 {
    // SAFETY: RDTSC is readable at ring 0 and has no memory operand.
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[cfg(target_arch = "aarch64")]
fn read_cycles() -> u64 {
    let value: u64;
    // SAFETY: CNTPCT_EL0 is readable at EL1; ISB orders the read against prior table writes.
    unsafe {
        core::arch::asm!("isb", "mrs {}, cntpct_el0", out(reg) value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn read_cycles() -> u64 {
    0
}

/// Batched allocation statistics `(calls, frames, wait_cycles, hold_cycles)`.
pub fn batch_stats() -> (u64, u64, u64, u64) {
    (
        BATCH_CALLS.load(Ordering::Acquire),
        BATCH_FRAMES.load(Ordering::Acquire),
        BATCH_WAIT_CYCLES.load(Ordering::Acquire),
        BATCH_HOLD_CYCLES.load(Ordering::Acquire),
    )
}

/// Frame-release statistics `(batches, frames, global_lock_acquisitions)`.
pub fn release_stats() -> (u64, u64, u64) {
    (
        RELEASE_BATCHES.load(Ordering::Acquire),
        RELEASE_FRAMES.load(Ordering::Acquire),
        RELEASE_LOCKS.load(Ordering::Acquire),
    )
}

/// Allocate up to `frames.len()` frames under one allocator lock and zero them afterwards.
///
/// Returns how many frames were filled. The lock is held only for the allocation walk; zeroing
/// happens after it is released so a large batch does not extend the critical section. A partial
/// result is valid and the caller maps exactly the returned frames (FreeBSD `vm_page_alloc`
/// batching; NetBSD `uvm_pagealloc`).
pub fn alloc_zeroed_batch(frames: &mut [PhysAddr]) -> usize {
    if frames.is_empty() {
        return 0;
    }
    let cpu = crate::sched::smp::percpu::this_cpu();
    let mut count = 0usize;
    // Consult this CPU's local magazine first: a warmed frame is returned without the global
    // allocator lock (FreeBSD `uma_zalloc_arg`/`cache_alloc_item`).
    if PERCPU_ENABLED.load(Ordering::Acquire)
        && let Some(magazine) = LOCAL.get(cpu)
    {
        let mut local = magazine.lock();
        while count < frames.len() {
            let Some(number) = local.pop() else {
                break;
            };
            let Some(physical) = number.checked_mul(PAGE_SIZE).map(PhysAddr) else {
                let _ = local.push(number);
                break;
            };
            local.hits = local.hits.saturating_add(1);
            if let Some(slot) = frames.get_mut(count) {
                *slot = physical;
            }
            count = count.saturating_add(1);
            BATCH_LOCAL_FRAMES.fetch_add(1, Ordering::AcqRel);
        }
    }

    let mut wait_cycles = 0u64;
    let mut hold_cycles = 0u64;
    if count < frames.len() {
        let wait_start = read_cycles();
        let mut guard = ALLOCATOR.lock();
        let wait_end = read_cycles();
        let Some(state) = guard.as_mut() else {
            drop(guard);
            // The allocator is not initialised: return the frames already taken from the local
            // magazine instead of leaking them.
            if let Some(magazine) = LOCAL.get(cpu) {
                let mut local = magazine.lock();
                for slot in frames.iter().take(count) {
                    let _ = local.push(slot.0 / PAGE_SIZE);
                }
            }
            return 0;
        };
        let mut offset = count;
        while offset < frames.len() {
            let frame = if state.percpu {
                state.cache.alloc(&mut state.buddy, cpu)
            } else {
                state.buddy.alloc(0)
            };
            let Ok(number) = frame else {
                break;
            };
            let Some(physical) = number.checked_mul(PAGE_SIZE).map(PhysAddr) else {
                let _ = state.free(number);
                break;
            };
            if let Some(slot) = frames.get_mut(offset) {
                *slot = physical;
            }
            offset = offset.saturating_add(1);
        }
        count = offset;
        state.note_pressure();
        let hold_end = read_cycles();
        drop(guard);
        wait_cycles = wait_end.saturating_sub(wait_start);
        hold_cycles = hold_end.saturating_sub(wait_end);
    }

    BATCH_CALLS.fetch_add(1, Ordering::AcqRel);
    BATCH_WAIT_CYCLES.fetch_add(wait_cycles, Ordering::AcqRel);
    BATCH_HOLD_CYCLES.fetch_add(hold_cycles, Ordering::AcqRel);

    let mut zeroed = 0usize;
    for frame in frames.iter().take(count) {
        let pointer = phys_to_virt(*frame);
        if pointer.is_null() {
            break;
        }
        // SAFETY: `frame` is freshly allocated and the HHDM maps it writable.
        unsafe {
            core::ptr::write_bytes(pointer, 0, PAGE_SIZE as usize);
        }
        zeroed = zeroed.saturating_add(1);
    }
    if zeroed != count {
        for frame in frames.iter().take(count) {
            let _ = free_frame(*frame);
        }
        return 0;
    }
    BATCH_FRAMES.fetch_add(count as u64, Ordering::AcqRel);
    count
}

/// Zero an owned frame through the direct mapping.
fn zero_allocation(phys: PhysAddr) -> Option<PhysAddr> {
    let pointer = phys_to_virt(phys);
    if pointer.is_null() {
        let _ = free_frame(phys);
        return None;
    }
    // SAFETY: `phys` is a freshly allocated frame and the HHDM maps it writable.
    unsafe {
        core::ptr::write_bytes(pointer, 0, PAGE_SIZE as usize);
    }
    Some(phys)
}

/// Allocate one frame and zero it through the HHDM.
pub fn alloc_zeroed_frame() -> Option<PhysAddr> {
    zero_allocation(alloc_frame()?)
}

/// Check the reserve and allocate under the same buddy lock, so concurrent
/// speculative fills also stop above the normal low-water minimum.
pub(crate) fn alloc_forward_frame() -> Option<PhysAddr> {
    let physical = {
        let mut state = ALLOCATOR.lock();
        let state = state.as_mut()?;
        if state.buddy.free_frames() <= state.free_minimum() {
            return None;
        }
        let number = state.buddy.alloc(0).ok()?;
        PhysAddr(number.checked_mul(PAGE_SIZE)?)
    };
    zero_allocation(physical)
}

/// Return every frame stranded in a local magazine to the buddy.
///
/// A contiguous run cannot use frames that a CPU is holding in its local magazine, so the
/// pressure path drains them first (FreeBSD `cache_drain` bounds the per-CPU bucket before the
/// zone allocates). The lock order is the documented local magazine then allocator.
fn drain_local_magazines() -> u64 {
    let mut drained = 0u64;
    for magazine in &LOCAL {
        let mut local = magazine.lock();
        if local.len == 0 {
            continue;
        }
        let mut state = ALLOCATOR.lock();
        let Some(state) = state.as_mut() else {
            break;
        };
        let mut moved = 0u64;
        while let Some(frame) = local.pop() {
            if state.buddy.free(frame, 0).is_ok() {
                moved = moved.saturating_add(1);
            }
        }
        if moved > 0 {
            MAGAZINE_DRAINS.fetch_add(1, Ordering::AcqRel);
            MAGAZINE_DRAINED.fetch_add(moved, Ordering::AcqRel);
            drained = drained.saturating_add(moved);
        }
    }
    drained
}

/// Allocate `pages` contiguous frames whose first frame is `align_pages`-aligned and whose last
/// frame is below `max_frame` (the DMA mask expressed in frame numbers).
pub fn alloc_contiguous(pages: u64, align_pages: u64, max_frame: u64) -> Option<PhysAddr> {
    alloc_contiguous_range(pages, align_pages, 0, max_frame)
}

/// Allocate contiguous frames wholly within `[min_frame, max_frame)`.
pub fn alloc_contiguous_range(
    pages: u64,
    align_pages: u64,
    min_frame: u64,
    max_frame: u64,
) -> Option<PhysAddr> {
    // Return stranded local frames first so their physical space is visible to the contiguous
    // walk; the drain is bounded by the magazine capacity and CPU count.
    drain_local_magazines();
    let mut state = ALLOCATOR.lock();
    let state = state.as_mut()?;
    let result = state
        .buddy
        .alloc_contiguous_range(pages, align_pages, min_frame, max_frame)
        .ok()
        .map(|frame| PhysAddr(frame.saturating_mul(PAGE_SIZE)));
    state.note_pressure();
    result
}

/// Result of the bounded frame-cache probe used by the S929 guest test.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCacheReport {
    /// Frames filled by the bounded batch allocation.
    pub batch_frames: usize,
    /// Frames the batch took from the local magazine.
    pub batch_local: usize,
    /// Frames the batch had to take from the central allocator.
    pub batch_global: usize,
    /// Every batch frame was zeroed.
    pub batch_zeroed: bool,
    /// The contiguous allocation succeeded.
    pub contiguous_ok: bool,
    /// Local magazine frames seen before the contiguous drain.
    pub stranded_before: usize,
    /// Frames the contiguous drain returned to the buddy.
    pub drained: u64,
    /// Local magazine frames after the contiguous drain.
    pub stranded_after: usize,
    /// Probe frames released at the end.
    pub freed: usize,
}

/// Probe the bounded batch and contiguous pressure paths; every resource is released.
pub fn cache_probe() -> FrameCacheReport {
    let mut report = FrameCacheReport::default();
    let Some(anchor) = alloc_frame() else {
        return report;
    };

    // Batch allocation must consult the local magazine: the anchor's refill left it populated.
    let local_before = BATCH_LOCAL_FRAMES.load(Ordering::Acquire);
    let mut batch = [PhysAddr(0); 8];
    let count = alloc_zeroed_batch(&mut batch);
    report.batch_frames = count;
    report.batch_local = usize::try_from(
        BATCH_LOCAL_FRAMES
            .load(Ordering::Acquire)
            .saturating_sub(local_before),
    )
    .unwrap_or(0);
    report.batch_global = count.saturating_sub(report.batch_local);
    report.batch_zeroed = match batch.first() {
        Some(frame) if count > 0 => {
            let pointer = phys_to_virt(*frame);
            if pointer.is_null() {
                false
            } else {
                let mut zeroed = true;
                let mut offset = 0usize;
                while offset < PAGE_SIZE as usize {
                    // SAFETY: `frame` is a freshly allocated frame and the HHDM maps it writable.
                    if unsafe { *pointer.add(offset) } != 0 {
                        zeroed = false;
                        break;
                    }
                    offset = offset.saturating_add(1);
                }
                zeroed
            }
        }
        _ => false,
    };

    // Refill the local magazine, then require the contiguous path to drain it under pressure.
    let stranded_anchor = alloc_frame();
    report.stranded_before = local_stats().3;
    let drained_before = MAGAZINE_DRAINED.load(Ordering::Acquire);
    let run = alloc_contiguous(8, 1, u64::MAX / PAGE_SIZE);
    report.contiguous_ok = run.is_some();
    report.drained = MAGAZINE_DRAINED
        .load(Ordering::Acquire)
        .saturating_sub(drained_before);
    report.stranded_after = local_stats().3;

    let mut freed = 0usize;
    if let Some(run) = run {
        let mut page = 0u64;
        while page < 8 {
            if free_frame(PhysAddr(
                run.0.saturating_add(page.saturating_mul(PAGE_SIZE)),
            ))
            .is_ok()
            {
                freed = freed.saturating_add(1);
            }
            page = page.saturating_add(1);
        }
    }
    if let Some(frames) = batch.get(..count) {
        freed = freed.saturating_add(free_batch(frames));
    }
    if let Some(frame) = stranded_anchor
        && free_frame(frame).is_ok()
    {
        freed = freed.saturating_add(1);
    }
    if free_frame(anchor).is_ok() {
        freed = freed.saturating_add(1);
    }
    report.freed = freed;
    report
}

/// Free one frame.
pub fn free_frame(phys: PhysAddr) -> Result<(), FreeError> {
    if !phys.0.is_multiple_of(PAGE_SIZE) {
        return Err(FreeError::OutOfRange);
    }
    RELEASE_LOCKS.fetch_add(1, Ordering::AcqRel);
    RELEASE_BATCHES.fetch_add(1, Ordering::AcqRel);
    let mut state = ALLOCATOR.lock();
    let state = state.as_mut().ok_or(FreeError::OutOfRange)?;
    let result = state.free(phys.0 / PAGE_SIZE);
    if result.is_ok() {
        RELEASE_FRAMES.fetch_add(1, Ordering::AcqRel);
    }
    result
}

/// Free a bounded batch of frames under one global allocator lock.
///
/// Capture teardown owns whole frames and releases them together. The ownership and reserved
/// checks still run per frame; only the lock acquisition is batched. Returns how many frames
/// were freed.
pub fn free_batch(frames: &[PhysAddr]) -> usize {
    if frames.is_empty() {
        return 0;
    }
    RELEASE_LOCKS.fetch_add(1, Ordering::AcqRel);
    RELEASE_BATCHES.fetch_add(1, Ordering::AcqRel);
    let mut freed = 0usize;
    let mut state = ALLOCATOR.lock();
    let Some(state) = state.as_mut() else {
        return 0;
    };
    for physical in frames {
        if !physical.0.is_multiple_of(PAGE_SIZE) {
            continue;
        }
        if state.free(physical.0 / PAGE_SIZE).is_ok() {
            freed = freed.saturating_add(1);
        }
    }
    RELEASE_FRAMES.fetch_add(freed as u64, Ordering::AcqRel);
    freed
}

impl State {
    fn free_minimum(&self) -> u64 {
        let stats = self.buddy.stats();
        let (low, _) = raven_pager::residency::watermarks(
            stats.total.saturating_sub(stats.reserved),
            crate::sched::smp::online_cpus(),
        );
        low
    }

    fn note_pressure(&self) {
        if self.buddy.free_frames() < self.free_minimum() {
            request_reclaim();
        }
    }

    fn free(&mut self, frame: u64) -> Result<(), FreeError> {
        match self.buddy.state(frame) {
            None => return Err(FreeError::OutOfRange),
            Some(FrameState::Free) => return Err(FreeError::DoubleFree),
            Some(FrameState::Reserved) => {
                // Loader/ACPI reclaim: free the reservation straight in the buddy.
                return self.buddy.release(frame).map_err(|_| FreeError::OutOfRange);
            }
            Some(FrameState::Allocated) => {}
        }
        if self.percpu {
            let cpu = crate::sched::smp::percpu::this_cpu();
            self.cache.free(&mut self.buddy, cpu, frame);
        } else {
            let _ = self.buddy.free(frame, 0);
        }
        Ok(())
    }
}

/// Mark `phys` as shared by one more address space.
///
/// The first share records two owners (the existing one and the new one); later shares
/// increment the count. The frame stays allocated until the count returns to zero and the last
/// owner releases it, or until that owner frees it directly.
pub fn share_frame(phys: PhysAddr) -> bool {
    let mut holds = FRAME_HOLDS.lock();
    let Some(index) = holds.index(phys.0) else {
        return false;
    };
    let count = holds.shares.get(index).copied().unwrap_or(0);
    let next = if count == 0 {
        2
    } else {
        count.saturating_add(1)
    };
    if let Some(slot) = holds.shares.get_mut(index) {
        *slot = next;
    }
    true
}

/// True when more than one address space maps `phys`.
pub fn is_shared(phys: PhysAddr) -> bool {
    let holds = FRAME_HOLDS.lock();
    holds
        .index(phys.0)
        .and_then(|index| holds.shares.get(index))
        .is_some_and(|count| *count != 0)
}

/// Drop one shared reference to `phys`.
///
/// A count of two means one owner remains: the entry is removed and the frame is *not* freed.
/// The remaining owner frees it through its normal teardown or unmap path.
pub fn release_shared(phys: PhysAddr) {
    let mut holds = FRAME_HOLDS.lock();
    let Some(index) = holds.index(phys.0) else {
        return;
    };
    let count = holds.shares.get(index).copied().unwrap_or(0);
    let next = if count > 2 {
        count.saturating_sub(1)
    } else if count != 0 {
        0
    } else {
        return;
    };
    if let Some(slot) = holds.shares.get_mut(index) {
        *slot = next;
    }
}

/// Current allocator statistics; zeros before initialisation.
pub fn stats() -> FrameStats {
    let snapshot = {
        let state = ALLOCATOR.lock();
        state.as_ref().map(|state| {
            (
                state.buddy.stats(),
                state
                    .cache
                    .cached_total()
                    .saturating_add(state.cache.remote_total()),
                state.usable_regions,
                state.percpu,
            )
        })
    };
    let Some((buddy, cache_cached, regions, percpu)) = snapshot else {
        return FrameStats::default();
    };
    let cached = cache_cached.saturating_add(local_stats().3) as u64;
    let free = buddy.free.saturating_add(cached);
    let accounted = buddy
        .free
        .saturating_add(buddy.reserved)
        .saturating_add(cached);
    FrameStats {
        total_bytes: buddy.total.saturating_mul(PAGE_SIZE),
        free_bytes: free.saturating_mul(PAGE_SIZE),
        cached_bytes: cached.saturating_mul(PAGE_SIZE),
        reserved_bytes: buddy.reserved.saturating_mul(PAGE_SIZE),
        allocated_bytes: buddy
            .total
            .saturating_sub(accounted)
            .saturating_mul(PAGE_SIZE),
        regions,
        percpu,
    }
}

/// Per-CPU magazine statistics; zeros before initialisation or for an unused CPU.
pub fn cpu_stats(cpu: usize) -> CpuFrameStats {
    let state = ALLOCATOR.lock();
    match state.as_ref() {
        Some(state) if cpu < NCPUS => state.cache.cpu_stats(cpu),
        _ => CpuFrameStats::default(),
    }
}

/// Convert a physical address to its HHDM virtual pointer; null when the HHDM is unavailable.
pub fn phys_to_virt(phys: PhysAddr) -> *mut u8 {
    let hhdm = HHDM_OFFSET.load(Ordering::Acquire);
    hhdm.checked_add(phys.0)
        .map(|address| address as *mut u8)
        .unwrap_or(core::ptr::null_mut())
}

/// The HHDM base recorded at initialisation; zero before initialisation.
pub fn hhdm_offset() -> u64 {
    HHDM_OFFSET.load(Ordering::Acquire)
}

/// Free every frame in `base..base + len`, returning how many frames became free.
///
/// Frames that are already free are skipped. The range is expected to be page aligned; a
/// misaligned base frees nothing. Used to reclaim the loader's reclaimable regions.
pub fn free_range(base: u64, len: u64) -> u64 {
    if !base.is_multiple_of(PAGE_SIZE) {
        return 0;
    }
    let frames = len >> 12;
    let mut freed = 0u64;
    let mut state = ALLOCATOR.lock();
    let Some(state) = state.as_mut() else {
        return 0;
    };
    let mut offset = 0u64;
    while offset < frames {
        let frame = (base >> 12).saturating_add(offset);
        if state.buddy.release(frame).is_ok() {
            freed = freed.saturating_add(1);
        }
        offset = offset.saturating_add(1);
    }
    freed
}

/// A boot-time soak of the frame allocator, run by the paging init when `frames_selftest=1`.
///
/// Exercises single-frame allocation and free with the per-CPU caches on and off, a contiguous
/// run, an out-of-memory probe, and conservation after draining. Allocation-free so it can run
/// before the heap exists.
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
pub fn selftest() -> bool {
    const SOAK_FRAMES: usize = 256;
    let mut frames = [0u64; SOAK_FRAMES];
    let mut ok = true;

    for enabled in [true, false] {
        set_percpu_enabled(enabled);
        let mut taken = 0usize;
        while taken < SOAK_FRAMES {
            match alloc_frame() {
                Some(phys) => {
                    frames[taken] = phys.0;
                    taken += 1;
                }
                None => break,
            }
        }
        // All frames distinct and page aligned.
        for i in 0..taken {
            if !frames[i].is_multiple_of(PAGE_SIZE) {
                ok = false;
            }
            for j in (i + 1)..taken {
                if frames[i] == frames[j] {
                    ok = false;
                }
            }
        }
        for frame in frames.iter().take(taken) {
            if free_frame(PhysAddr(*frame)).is_err() {
                ok = false;
            }
        }
        kprintln!(
            "frames: soak percpu={} allocated={} ok={}",
            if enabled { "on" } else { "off" },
            taken,
            ok
        );
    }

    // Contiguous run: 32 frames, 8-frame aligned, freed frame by frame as DMA teardown does.
    if let Some(run) = alloc_contiguous(32, 8, u64::MAX / PAGE_SIZE) {
        if run.0 % (8 * PAGE_SIZE) != 0 {
            ok = false;
        }
        for page in 0..32u64 {
            if free_frame(PhysAddr(run.0 + page * PAGE_SIZE)).is_err() {
                ok = false;
            }
        }
        kprintln!("frames: contiguous ok");
    } else {
        ok = false;
        kprintln!("frames: contiguous failed");
    }

    // Drain every CPU cache so the conservation check sees the buddy's real free count.
    set_percpu_enabled(false);
    let before = stats();
    let mut probe = 0usize;
    while probe < 4096 {
        let Some(phys) = alloc_frame() else {
            break;
        };
        frames[0] = phys.0;
        if free_frame(phys).is_err() {
            ok = false;
        }
        probe += 1;
    }
    let after = stats();
    if before.free_bytes != after.free_bytes {
        ok = false;
    }
    kprintln!(
        "frames: oom probe={} free_before={} free_after={} ok={}",
        probe,
        before.free_bytes,
        after.free_bytes,
        ok
    );
    set_percpu_enabled(true);
    ok
}

/// Reset the hold table for host tests.
#[cfg(test)]
pub(crate) fn test_reset_holds(base: u64, count: u64) {
    let mut holds = FRAME_HOLDS.lock();
    holds.base = base;
    holds.count = count;
    holds.pins.fill(0);
    holds.shares.fill(0);
}
/// Current pin count and deferred-free flag for `physical` in host tests.
#[cfg(test)]
pub(crate) fn test_pin_state(physical: u64) -> (u16, bool) {
    let holds = FRAME_HOLDS.lock();
    let Some(index) = holds.index(physical) else {
        return (0, false);
    };
    let entry = holds.pins.get(index).copied().unwrap_or(0);
    (entry & PIN_COUNT_MASK, entry & PIN_PENDING_FREE != 0)
}

/// Current share count for `physical` in host tests.
#[cfg(test)]
pub(crate) fn test_share_count(physical: u64) -> u16 {
    let holds = FRAME_HOLDS.lock();
    holds
        .index(physical)
        .and_then(|index| holds.shares.get(index))
        .copied()
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "frame_ut.rs"]
mod tests;
