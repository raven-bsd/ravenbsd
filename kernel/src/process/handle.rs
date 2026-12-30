// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Kernel objects stored in a process handle table.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::Rights;
use raven_handles::HandleTable;
use raven_kmem::Shared;
use raven_pager::backing::{FileKey, LeaseToken, ProviderId};
use raven_pager::managed::ManagedPacket;
use spin::Mutex;

#[cfg(target_arch = "aarch64")]
use crate::arch::aarch64::ipc::{PendingRequest, SchemeFile, SchemeServer};
use crate::driver::DmaBuffer;
use crate::driver::irq::Irq;
use crate::event::{EventQueue, Timer, UserEvent};
#[cfg(target_arch = "x86_64")]
use crate::ipc::{PendingRequest, SchemeFile, SchemeServer};
use crate::memory::frame;
use crate::memory::mapping_pin::MappingPin;

use super::Process;
use super::thread::Thread;

/// Next pager object id (the page wait queue key).
static NEXT_OBJECT_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// Live pager-backed objects (S17 leak evidence).
static PAGER_OBJECTS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Live pager-backed objects.
pub fn pager_objects() -> u64 {
    PAGER_OBJECTS.load(core::sync::atomic::Ordering::Acquire)
}

/// The process that owns a pager-backed object and the handle value it uses as the pager key.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub struct PagerEndpoint {
    process: Weak<Process>,
}

/// Plain frame storage of one memory object.
///
/// An ordinary object is eager: every page owns a resident frame, so the store is a dense array.
/// The exact provider lease a pager-backed object must release at its last client reference.
///
/// The kernel copies this descriptor from the pager after `MEMOBJ_CREATE(PAGER)`; it is the
/// only authority for the deferred managed `FileRelease`. A zero provider, incarnation, backing
/// or token is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagerRelease {
    /// Registered provider instance.
    pub provider: u64,
    /// Provider-local inode.
    pub ino: u64,
    /// Nonzero incarnation.
    pub incarnation: u64,
    /// Live backing identity.
    pub backing: u64,
    /// Published content sequence.
    pub seq: u64,
    /// Exact lease token.
    pub token: u64,
}

/// An unpublished pager frame. Only the request owns these bytes until
/// the successful completion hands the frame to the object. Failure,
/// cancellation and stale completions all return it to the allocator.
pub(crate) struct FillFrame(frame::PhysAddr);

impl FillFrame {
    pub(crate) fn new() -> Result<Self, Errno> {
        frame::alloc_zeroed_frame().map(Self).ok_or(Errno::ENOMEM)
    }

    pub(crate) fn forward() -> Option<Self> {
        frame::alloc_forward_frame().map(Self)
    }

    pub(crate) fn prefix(&mut self, len: usize) -> Result<&mut [u8], Errno> {
        if len == 0 || len > frame::PAGE_SIZE as usize {
            return Err(Errno::EINVAL);
        }
        let address = frame::phys_to_virt(self.0);
        // SAFETY: alloc_zeroed_frame verified the direct mapping. The
        // unique borrow ends before publication or release of the frame.
        Ok(unsafe { core::slice::from_raw_parts_mut(address, len) })
    }

    fn into_physical(self) -> u64 {
        let physical = self.0.0;
        core::mem::forget(self);
        physical
    }
}

impl Drop for FillFrame {
    fn drop(&mut self) {
        let _ = frame::free_frame(self.0);
    }
}

/// A pager-backed object is lazy: only a page the pager has supplied has a frame, so the store
/// holds just those pages. This is the resident-frame half of the NetBSD `uvm_pagelookup`
/// seam (`sys/uvm/uvm_page.c`): a page the pager never populated has no entry.
enum FrameStore {
    /// One resident frame per page, indexed by page number.
    Resident(Vec<u64>),
    /// Resident frames of a lazy pager object, sorted by page number.
    Sparse(Vec<(usize, u64)>),
}

/// Free every frame in a dense resident list.
fn free_frames(frames: &[u64]) {
    for physical in frames {
        let _ = frame::free_frame(frame::PhysAddr(*physical));
    }
}

impl FrameStore {
    /// Allocate and zero one frame per page in bounded batches.
    ///
    /// A partial batch frees the frames it received and every frame allocated so far, so a failed
    /// construction returns the whole reservation (`alloc_zeroed_batch` is the donor-batched
    /// allocation already used by the anonymous map path).
    fn resident(pages: usize) -> Result<Self, Errno> {
        /// Frames allocated under one allocator lock; matches the anonymous map batch.
        const BATCH: usize = 64;
        let mut frames = Vec::new();
        frames.try_reserve(pages).map_err(|_| Errno::ENOMEM)?;
        let mut batch = [frame::PhysAddr(0); BATCH];
        let mut allocated = 0usize;
        while allocated < pages {
            let want = core::cmp::min(BATCH, pages.saturating_sub(allocated));
            let Some(slots) = batch.get_mut(..want) else {
                free_frames(&frames);
                return Err(Errno::ENOMEM);
            };
            let count = frame::alloc_zeroed_batch(slots);
            let Some(filled) = batch.get(..count) else {
                free_frames(&frames);
                return Err(Errno::ENOMEM);
            };
            for physical in filled {
                frames.push(physical.0);
            }
            allocated = allocated.saturating_add(count);
            if count < want {
                free_frames(&frames);
                return Err(Errno::ENOMEM);
            }
        }
        Ok(Self::Resident(frames))
    }

    /// An empty lazy frame store.
    fn sparse() -> Self {
        Self::Sparse(Vec::new())
    }

    /// Resident frame of `page`.
    fn get(&self, page: usize) -> Option<u64> {
        match self {
            Self::Resident(frames) => frames.get(page).copied(),
            Self::Sparse(frames) => {
                let position = frames
                    .binary_search_by_key(&page, |(index, _)| *index)
                    .ok()?;
                frames.get(position).map(|(_, physical)| *physical)
            }
        }
    }

    /// Number of frame slots held.
    fn slots(&self) -> usize {
        match self {
            Self::Resident(frames) => frames.len(),
            Self::Sparse(frames) => frames.len(),
        }
    }

    /// Heap bytes held by the slot storage.
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Resident(frames) => frames
                .capacity()
                .saturating_mul(core::mem::size_of::<u64>()),
            Self::Sparse(frames) => frames
                .capacity()
                .saturating_mul(core::mem::size_of::<(usize, u64)>()),
        }
    }

    /// Free every resident frame.
    fn free(&mut self) {
        match self {
            Self::Resident(frames) => {
                for physical in frames.drain(..) {
                    let _ = frame::free_frame(frame::PhysAddr(physical));
                }
            }
            Self::Sparse(frames) => {
                for (_, physical) in frames.drain(..) {
                    if !frame::defer_pinned_free(physical) {
                        let _ = frame::free_frame(frame::PhysAddr(physical));
                    }
                }
            }
        }
    }
}

struct MemState {
    frames: FrameStore,
    /// Pager page state; `None` for an ordinary eager object, which carries no pager record.
    pages: Option<raven_pager::PagerObject>,
}

/// A memory object.
///
/// Anonymous objects are eager: every frame is allocated and present. Pager-backed objects are
/// lazy: `frames` holds `None` until the pager supplies the page, and `pages` is the pure page
/// state machine. The state lock is a leaf; callers take it, release it and only then wake the
/// page wait queue, so it never nests with the address-space lock or the wait-queue lock.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub struct MemObject {
    id: u64,
    pages: usize,
    state: Mutex<MemState>,
    waiters: crate::sched::wait::WaitQueue,
    pager: Option<PagerEndpoint>,
    pager_handle: core::sync::atomic::AtomicU32,
    /// Provider lease released at the last client handle/mapping.
    release: Mutex<Option<(PagerRelease, Option<crate::ipc::router::PagerSlot>)>>,
    /// Managed provider backing, set by `FILE_BACKING_CTL GRANT`.
    managed: Mutex<Option<ManagedBacking>>,
    /// Published logical file size for managed page staging.
    content_size: AtomicU64,
    /// Live client handles plus mappings; the pager's own handle is not counted.
    client_refs: AtomicU32,
    /// Mappings retained by a deferred address-space destruction while a temporary root borrow
    /// still depends on them; non-zero blocks backing shrink/reclamation.
    borrowed_mappings: MappingPin,
}

/// Exact provider identity of one managed backing.
#[derive(Clone)]
pub struct ManagedBacking {
    /// Resolve a live operation against the original registration. An
    /// inactive object must never keep that registration or its owner alive.
    pub registration: alloc::sync::Weak<crate::syscall::file_backing::ProviderCtl>,
    /// Provider file identity.
    pub key: FileKey,
    /// The provider understands bounded forward fills.
    pub forward_fill: bool,
    /// Live backing id.
    pub backing: u64,
    /// Published content sequence at grant.
    pub seq: u64,
    /// Exact lease token.
    pub lease: LeaseToken,
}

#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
impl MemObject {
    /// Allocate `pages` zeroed frames. On failure every frame allocated so far is returned.
    pub fn new(pages: u64) -> Result<Shared<MemObject>, Errno> {
        let pages = usize::try_from(pages).map_err(|_| Errno::ENOMEM)?;
        // An ordinary object is plain eager frame storage: it carries no pager page table.
        let frames = FrameStore::resident(pages)?;
        Shared::try_new(MemObject {
            id: NEXT_OBJECT_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
            pages,
            state: Mutex::new(MemState {
                frames,
                pages: None,
            }),
            waiters: crate::sched::wait::WaitQueue::new(),
            pager: None,
            pager_handle: core::sync::atomic::AtomicU32::new(0),
            release: Mutex::new(None),
            managed: Mutex::new(None),
            content_size: AtomicU64::new(
                u64::try_from(pages)
                    .unwrap_or(u64::MAX)
                    .saturating_mul(frame::PAGE_SIZE),
            ),
            client_refs: AtomicU32::new(0),
            borrowed_mappings: MappingPin::new(),
        })
        .map_err(|_| Errno::ENOMEM)
    }

    /// Create a lazy pager-backed object; the caller becomes the pager.
    pub fn new_paged(pages: u64, pager: &Arc<Process>) -> Result<Shared<MemObject>, Errno> {
        let pages = usize::try_from(pages).map_err(|_| Errno::ENOMEM)?;
        let page_states = raven_pager::PagerObject::new(pages).ok_or(Errno::ENOMEM)?;
        PAGER_OBJECTS.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
        Shared::try_new(MemObject {
            id: NEXT_OBJECT_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
            pages,
            state: Mutex::new(MemState {
                frames: FrameStore::sparse(),
                pages: Some(page_states),
            }),
            waiters: crate::sched::wait::WaitQueue::new(),
            pager: Some(PagerEndpoint {
                process: Arc::downgrade(pager),
            }),
            pager_handle: core::sync::atomic::AtomicU32::new(0),
            release: Mutex::new(None),
            managed: Mutex::new(None),
            content_size: AtomicU64::new(
                u64::try_from(pages)
                    .unwrap_or(u64::MAX)
                    .saturating_mul(frame::PAGE_SIZE),
            ),
            client_refs: AtomicU32::new(0),
            borrowed_mappings: MappingPin::new(),
        })
        .map_err(|_| Errno::ENOMEM)
    }

    /// Attach the managed provider identity used by the page service.
    pub fn set_managed(&self, managed: ManagedBacking) {
        *self.managed.lock() = Some(managed);
    }

    /// The managed backing, when this object is provider-owned.
    pub fn managed(&self) -> Option<ManagedBacking> {
        self.managed.lock().clone()
    }

    /// Borrowed-mapping counter cell used for all-or-nothing pin sets.
    pub(crate) fn borrowed_mapping_pin(&self) -> &MappingPin {
        &self.borrowed_mappings
    }

    /// Try to retain one deferred-destruction mapping pin (fails closed at saturation).
    pub(crate) fn try_add_borrowed_mapping(&self) -> bool {
        self.borrowed_mappings.try_acquire()
    }

    /// Release one pin previously acquired with [`Self::try_add_borrowed_mapping`].
    pub(crate) fn remove_borrowed_mapping(&self) {
        self.borrowed_mappings.release();
    }

    /// True while deferred destruction retains a borrowed mapping of this object.
    pub(crate) fn has_borrowed_mapping(&self) -> bool {
        self.borrowed_mappings.is_pinned()
    }

    /// Only the backing index's lease may remain. File mapping drops run
    /// after TLB acknowledgement. A PageIn/Out or failed write is ineligible.
    pub fn inactive_clean(&self) -> bool {
        if crate::memory::uspace::is_contained_backing_id(self.id) {
            return false;
        }
        let state = self.state.lock();
        self.client_refs.load(Ordering::Acquire) == 1
            && !self.borrowed_mappings.is_pinned()
            && state
                .pages
                .as_ref()
                .is_some_and(|p| p.records() == state.frames.slots() && p.inactive_clean())
    }

    /// Only the index may own the object while starting last-use writeback.
    pub fn next_writeback(&self, cursor: usize) -> Option<usize> {
        if crate::memory::uspace::is_contained_backing_id(self.id) {
            return None;
        }
        let state = self.state.lock();
        if self.client_refs.load(Ordering::Acquire) != 1 || self.borrowed_mappings.is_pinned() {
            return None;
        }
        state.pages.as_ref()?.next_writeback(cursor)
    }

    /// Caller holds the provider index and has revalidated the idle ticket.
    /// Remove only paired sparse records. Return detached frames to the
    /// allocator after leaving both locks, respecting outstanding usercopy pins.
    pub fn reclaim_inactive(&self, out: &mut [frame::PhysAddr]) -> usize {
        if crate::memory::uspace::is_contained_backing_id(self.id) {
            return 0;
        }
        let mut state = self.state.lock();
        if self.client_refs.load(Ordering::Acquire) != 1 || self.borrowed_mappings.is_pinned() {
            return 0;
        }
        let MemState {
            frames: FrameStore::Sparse(frames),
            pages: Some(pages),
        } = &mut *state
        else {
            return 0;
        };
        let mut count = 0usize;
        for slot in out {
            let Some(&(page, physical)) = frames.last() else {
                break;
            };
            if !pages.reclaim_last(page) {
                break;
            }
            frames.pop();
            *slot = frame::PhysAddr(physical);
            count = count.saturating_add(1);
        }
        count
    }

    /// Publish the logical file size used to bound one staged page body.
    pub fn set_content_size(&self, size: u64) {
        self.content_size.store(size, Ordering::Release);
    }

    /// The published logical file size.
    pub fn content_size(&self) -> u64 {
        self.content_size.load(Ordering::Acquire)
    }

    /// Copy the valid prefix of one resident page into `out`.
    ///
    /// The caller supplies the exact length derived from the published size; a shorter or
    /// longer request never exposes bytes outside the page or the file.
    pub fn copy_page_out(
        &self,
        index: u64,
        generation: u64,
        out: &mut [u8],
    ) -> Result<usize, Errno> {
        let index = usize::try_from(index).map_err(|_| Errno::EINVAL)?;
        let valid = usize::try_from(
            self.content_size().saturating_sub(
                u64::try_from(index)
                    .unwrap_or(u64::MAX)
                    .saturating_mul(frame::PAGE_SIZE),
            ),
        )
        .unwrap_or(usize::MAX)
        .min(frame::PAGE_SIZE as usize);
        if out.len() != valid {
            return Err(Errno::EINVAL);
        }
        let state = self.state.lock();
        if !state
            .pages
            .as_ref()
            .is_some_and(|p| p.page_out_pending(index, generation))
        {
            return Err(Errno::ESTALE);
        }
        let physical = state.frames.get(index).ok_or(Errno::ENOENT)?;
        let source = frame::phys_to_virt(frame::PhysAddr(physical));
        if source.is_null() {
            return Err(Errno::EFAULT);
        }
        // SAFETY: `physical` is the live frame of `index`; `valid` stays inside the page and
        // `out`, and the state lock excludes a simultaneous truncate.
        unsafe {
            core::ptr::copy_nonoverlapping(source, out.as_mut_ptr(), valid);
        }
        Ok(valid)
    }

    /// Merge committed provider bytes into resident pages.
    ///
    /// Absent pages stay absent; a later fault reads the provider's committed bytes. This is the
    /// exact-prefix merge of assessment §5.2, not a page fill from older storage.
    pub fn write_resident(&self, offset: u64, data: &[u8]) -> Result<(), Errno> {
        let mut done = 0usize;
        while done < data.len() {
            let pos = offset
                .checked_add(u64::try_from(done).map_err(|_| Errno::EOVERFLOW)?)
                .ok_or(Errno::EOVERFLOW)?;
            let page = pos / frame::PAGE_SIZE;
            let inside = usize::try_from(pos % frame::PAGE_SIZE).map_err(|_| Errno::EINVAL)?;
            let chunk = (frame::PAGE_SIZE as usize)
                .saturating_sub(inside)
                .min(data.len().saturating_sub(done));
            let state = self.state.lock();
            if let Some(physical) = state.frames.get(page as usize) {
                let destination = frame::phys_to_virt(frame::PhysAddr(physical));
                if destination.is_null() {
                    return Err(Errno::EFAULT);
                }
                // SAFETY: the destination is the live frame of `page`, `inside + chunk` stays
                // in the page, and `done + chunk` stays in `data`.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        data.as_ptr().add(done),
                        destination.add(inside),
                        chunk,
                    );
                }
            }
            done = done.saturating_add(chunk);
        }
        Ok(())
    }

    /// Copy the resident prefix of a backing range.
    ///
    /// Returns `(copied, next)`; `next` is the first byte not copied because its page is not
    /// resident. The provider can continue with a raw read from that boundary.
    pub fn read_resident(&self, offset: u64, out: &mut [u8]) -> Result<(usize, u64), Errno> {
        let size = self.content_size();
        let mut done = 0usize;
        while done < out.len() {
            let pos = offset
                .checked_add(u64::try_from(done).map_err(|_| Errno::EOVERFLOW)?)
                .ok_or(Errno::EOVERFLOW)?;
            if pos >= size {
                return Ok((done, pos));
            }
            let page = pos / frame::PAGE_SIZE;
            let inside = usize::try_from(pos % frame::PAGE_SIZE).map_err(|_| Errno::EINVAL)?;
            let valid = usize::try_from(size.saturating_sub(pos))
                .unwrap_or(usize::MAX)
                .min((frame::PAGE_SIZE as usize).saturating_sub(inside))
                .min(out.len().saturating_sub(done));
            let state = self.state.lock();
            let physical = {
                let Some(physical) = state
                    .frames
                    .get(usize::try_from(page).map_err(|_| Errno::EINVAL)?)
                else {
                    let next = state
                        .pages
                        .as_ref()
                        .and_then(|pages| {
                            pages.next_resident(usize::try_from(page).unwrap_or(usize::MAX))
                        })
                        .map(|next| {
                            u64::try_from(next)
                                .unwrap_or(u64::MAX)
                                .saturating_mul(frame::PAGE_SIZE)
                        })
                        .unwrap_or_else(|| offset.saturating_add(out.len() as u64));
                    return Ok((done, next.max(pos)));
                };
                if !matches!(
                    state
                        .pages
                        .as_ref()
                        .map(|pages| pages.state(usize::try_from(page).unwrap_or(usize::MAX))),
                    Some(Some(
                        raven_pager::PageState::Present
                            | raven_pager::PageState::Dirty
                            | raven_pager::PageState::Writing
                    ))
                ) {
                    let next = state
                        .pages
                        .as_ref()
                        .and_then(|pages| {
                            pages.next_resident(usize::try_from(page).unwrap_or(usize::MAX))
                        })
                        .map(|next| {
                            u64::try_from(next)
                                .unwrap_or(u64::MAX)
                                .saturating_mul(frame::PAGE_SIZE)
                        })
                        .unwrap_or_else(|| offset.saturating_add(out.len() as u64));
                    return Ok((done, next.max(pos)));
                }
                physical
            };
            let source = frame::phys_to_virt(frame::PhysAddr(physical));
            if source.is_null() {
                return Err(Errno::EFAULT);
            }
            // SAFETY: the source is the live frame of `page`, `inside + valid` stays in the
            // page, and `done + valid` stays in `out`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    source.add(inside),
                    out.as_mut_ptr().add(done),
                    valid,
                );
            }
            done = done.saturating_add(valid);
        }
        Ok((done, offset.saturating_add(done as u64)))
    }

    /// An mmap store into the unused end of the last page must never
    /// become file contents. Clear the padding before extending, then
    /// merge just the bytes actually written by the provider.
    pub fn clear_eof_padding(&self, eof: u64) -> Result<(), Errno> {
        let tail = (eof % frame::PAGE_SIZE) as usize;
        if tail == 0 {
            return Ok(());
        }
        let index = usize::try_from(eof / frame::PAGE_SIZE).map_err(|_| Errno::EINVAL)?;
        let state = self.state.lock();
        if let Some(physical) = state.frames.get(index) {
            let destination = frame::phys_to_virt(frame::PhysAddr(physical));
            if destination.is_null() {
                return Err(Errno::EFAULT);
            }
            // SAFETY: the state lock pins this frame and the suffix
            // tail..PAGE_SIZE is entirely inside its direct mapping.
            unsafe {
                core::ptr::write_bytes(
                    destination.add(tail),
                    0,
                    (frame::PAGE_SIZE as usize).saturating_sub(tail),
                );
            }
        }
        Ok(())
    }

    /// Drop resident state at or above `new_size` after a committed shrink.
    ///
    /// The partial page keeps its prefix up to the new EOF and its tail is zeroed; full pages
    /// beyond the boundary lose their frames and page records. The object's maximum page count
    /// is unchanged so a later grow can fault fresh zero-backed pages.
    pub fn truncate_from(&self, new_size: u64) -> Result<(), Errno> {
        if crate::memory::uspace::is_contained_backing_id(self.id) {
            return Err(Errno::EIO);
        }
        self.set_content_size(new_size);
        self.clear_eof_padding(new_size)?;
        let first = new_size.div_ceil(frame::PAGE_SIZE);
        {
            let mut state = self.state.lock();
            if let Some(pages) = state.pages.as_mut() {
                pages.truncate_from(usize::try_from(first).map_err(|_| Errno::EINVAL)?);
            }
            // Sparse pages may be separated by any number of absent pages.
            // Do not stop at the first hole or allocate a second frame list.
            if let FrameStore::Sparse(frames) = &mut state.frames {
                let at = frames.partition_point(|&(page, _)| (page as u64) < first);
                for (_, physical) in frames.drain(at..) {
                    if !frame::defer_pinned_free(physical) {
                        let _ = frame::free_frame(frame::PhysAddr(physical));
                    }
                }
            }
        }
        // Joined fills and writebacks must recheck the retired operation
        // even if its later reply now fails the generation check.
        self.waiters.wake_all();
        Ok(())
    }

    /// Set the pager key (the handle value the pager received from `MEMOBJ_CREATE`).
    pub fn set_pager_handle(&self, handle: u32) {
        self.pager_handle
            .store(handle, core::sync::atomic::Ordering::Release);
    }

    /// True for a pager-backed object.
    pub fn is_paged(&self) -> bool {
        self.pager.is_some()
    }

    /// The pager process, if it is still alive.
    pub fn pager_process(&self) -> Option<Arc<Process>> {
        self.pager
            .as_ref()
            .and_then(|endpoint| endpoint.process.upgrade())
    }

    /// The pager's object handle value.
    pub fn pager_handle(&self) -> u32 {
        self.pager_handle
            .load(core::sync::atomic::Ordering::Acquire)
    }

    /// True when `process` is this object's registered pager.
    pub fn is_pager(&self, process: &Arc<Process>) -> bool {
        self.pager_process()
            .is_some_and(|pager| Arc::ptr_eq(&pager, process))
    }

    /// Attach the provider lease that must be released at the last client reference.
    ///
    /// The descriptor is single-use: a second attach is `EBUSY`, and a zero provider,
    /// incarnation, backing or token is rejected before any state changes.
    pub fn set_release(&self, release: PagerRelease) -> Result<(), Errno> {
        if release.provider == 0
            || release.incarnation == 0
            || release.backing == 0
            || release.token == 0
        {
            return Err(Errno::EINVAL);
        }
        let mut slot = self.release.lock();
        if slot.is_some() {
            return Err(Errno::EBUSY);
        }
        let server = self.pager_process().ok_or(Errno::ESRCH)?;
        *slot = Some((
            release,
            Some(crate::ipc::router::PagerSlot::reserve(&server)?),
        ));
        Ok(())
    }

    /// True once the pager attached a release descriptor.
    pub fn has_release(&self) -> bool {
        self.release.lock().is_some()
    }

    /// Account one live client handle or mapping.
    ///
    /// The pager's own handle is not a client reference and must not call this.
    pub fn add_client_ref(&self) {
        if self.has_release() {
            self.client_refs.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Retire one client handle or mapping; the last one queues the exact `FileRelease`.
    pub fn remove_client_ref(&self) {
        if !self.has_release() {
            return;
        }
        let previous = self.client_refs.fetch_sub(1, Ordering::AcqRel);
        if previous == 0 {
            // A teardown path that did not install a count must not wrap the counter.
            self.client_refs.fetch_add(1, Ordering::AcqRel);
            return;
        }
        if previous == 1 {
            self.queue_release();
        }
    }

    /// Queue the managed release for the provider's receive loop.
    ///
    /// This runs in unmap, close and process-teardown contexts, including a retiring thread, so
    /// it only builds the packet and queues it under the router's spin lock; it never waits for
    /// the provider.
    fn queue_release(&self) {
        // Keep the immutable descriptor after delivery: the pager must not
        // attach a second lease or send FileRelease twice for this object.
        let (release, slot) = {
            let mut record = self.release.lock();
            let Some((release, link)) = record.as_mut() else {
                return;
            };
            let Some(slot) = link.take() else { return };
            (*release, slot)
        };
        let Some(server) = self.pager_process() else {
            return;
        };
        let Some(provider) = ProviderId::new(release.provider) else {
            return;
        };
        let Some(key) = FileKey::new(provider, release.ino, release.incarnation) else {
            return;
        };
        let Some(lease) = LeaseToken::new(release.token) else {
            return;
        };
        let packet = ManagedPacket::release(key, release.backing, lease);
        crate::ipc::router::defer_pager_release(&server, slot, packet);
    }

    /// Allocate page-rounded frames and copy `bytes` into them. Padding stays zeroed.
    pub fn from_bytes(bytes: &[u8]) -> Result<Shared<MemObject>, Errno> {
        let pages = bytes.len().div_ceil(frame::PAGE_SIZE as usize);
        let pages = u64::try_from(pages.max(1)).map_err(|_| Errno::EINVAL)?;
        let object = MemObject::new(pages)?;
        let mut index = 0u64;
        let mut copied = 0usize;
        while copied < bytes.len() {
            let Some(physical) = object.frame_at(index) else {
                return Err(Errno::ENOMEM);
            };
            let destination = frame::phys_to_virt(frame::PhysAddr(physical));
            if destination.is_null() {
                return Err(Errno::ENOMEM);
            }
            let chunk = core::cmp::min(
                frame::PAGE_SIZE as usize,
                bytes.len().saturating_sub(copied),
            );
            // SAFETY: `destination` is a fresh frame mapped writable through the HHDM and `chunk`
            // stays within both the frame and the remaining source bytes.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr().add(copied), destination, chunk);
            }
            copied = copied.saturating_add(chunk);
            index = index.saturating_add(1);
        }
        Ok(object)
    }

    /// Length in bytes.
    pub fn len(&self) -> u64 {
        let pages = self
            .state
            .lock()
            .pages
            .as_ref()
            .map_or(self.pages, raven_pager::PagerObject::len);
        u64::try_from(pages)
            .unwrap_or(u64::MAX)
            .saturating_mul(frame::PAGE_SIZE)
    }

    /// Extend a paged object's reservation without changing its logical content size.
    pub fn reserve_pages(&self, pages: u64) -> Result<(), Errno> {
        let pages = usize::try_from(pages).map_err(|_| Errno::ENOMEM)?;
        let mut state = self.state.lock();
        let object = state.pages.as_mut().ok_or(Errno::EINVAL)?;
        object.reserve_pages(pages);
        Ok(())
    }

    /// Unique object id used by shared-futex keys (PG-4).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Physical frame for `index` if the page is present.
    pub fn frame_at(&self, index: u64) -> Option<u64> {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.state.lock().frames.get(index))
    }

    /// Page state. An ordinary object has no pager page table: a resident frame is `Present`.
    pub fn page_state(&self, index: u64) -> Option<raven_pager::PageState> {
        let Ok(index) = usize::try_from(index) else {
            return None;
        };
        let state = self.state.lock();
        match state.pages.as_ref() {
            Some(pages) => pages.state(index),
            None => state
                .frames
                .get(index)
                .map(|_| raven_pager::PageState::Present),
        }
    }

    /// Outstanding writable state prevents turning the file into executable text.
    pub fn has_writable_pages(&self) -> bool {
        self.state
            .lock()
            .pages
            .as_ref()
            .is_some_and(|pages| pages.has_writable_pages())
    }

    /// True when the page can be mapped now.
    pub fn page_ready(&self, index: u64) -> bool {
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        let state = self.state.lock();
        match state.pages.as_ref() {
            Some(pages) => pages.ready(index),
            None => state.frames.get(index).is_some(),
        }
    }

    /// Reserve a single owner for each page in a forward fill.
    pub fn begin_page_in_run(&self, index: u64, limit: u8) -> (raven_pager::PageIn, u64, u8) {
        let Ok(index) = usize::try_from(index) else {
            return (raven_pager::PageIn::Failed, 0, 0);
        };
        let mut state = self.state.lock();
        let resident = state.frames.get(index).is_some();
        match state.pages.as_mut() {
            Some(pages) => pages.begin_page_in_run(index, limit),
            None if resident => (raven_pager::PageIn::Present, 0, 0),
            None => (raven_pager::PageIn::Failed, 0, 0),
        }
    }

    /// Return the supplied prefix for the mapping's next-fault predictor.
    pub fn ready_prefix(&self, index: u64, limit: u8) -> u8 {
        let state = self.state.lock();
        let Some(pages) = state.pages.as_ref() else {
            return 0;
        };
        (0..limit)
            .find(|&offset| !pages.ready(index.saturating_add(u64::from(offset)) as usize))
            .unwrap_or(limit)
    }

    /// An unsupplied optional page must let its joined fault own the retry.
    pub fn abandon_optional_fills(&self, index: u64, generation: u64, count: u8) {
        for offset in (1..u64::from(count)).rev() {
            self.abandon_page_in(
                index.saturating_add(offset),
                generation.saturating_add(offset),
            );
        }
    }

    /// Publish under the frame-store lock. Managed replies must still own
    /// the fill. Reserve both sparse records before either becomes visible.
    pub(crate) fn supply_frame(
        &self,
        index: u64,
        fill: FillFrame,
        generation: Option<u64>,
    ) -> Result<(), Errno> {
        let index = usize::try_from(index).map_err(|_| Errno::EINVAL)?;
        let mut state = self.state.lock();
        let MemState {
            frames: FrameStore::Sparse(frames),
            pages: Some(pager),
        } = &mut *state
        else {
            return Err(Errno::EINVAL);
        };
        if generation.is_some() && pager.page_in_owner(index) != generation {
            return Err(Errno::ESTALE);
        }
        let current = pager.state(index);
        if !matches!(
            current,
            Some(raven_pager::PageState::Absent | raven_pager::PageState::InFlight)
        ) {
            return Err(Errno::EBUSY);
        }
        let Err(position) = frames.binary_search_by_key(&index, |(page, _)| *page) else {
            return Err(Errno::EBUSY);
        };
        frames.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
        match pager.supply(index) {
            Ok(()) => {}
            Err(raven_pager::SupplyError::NoMemory) => return Err(Errno::ENOMEM),
            Err(_) => return Err(Errno::EBUSY),
        }
        frames.insert(position, (index, fill.into_physical()));
        drop(state);
        let _ = self.waiters.wake(self.id, index as u64, usize::MAX);
        Ok(())
    }

    /// Abandon an in-flight PageIn after the initiating client died.
    pub fn abandon_page_in(&self, index: u64, generation: u64) -> bool {
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        let abandoned = {
            let mut state = self.state.lock();
            state.pages.as_mut().is_some_and(|pages| {
                pages.page_in_owner(index) == Some(generation) && pages.abandon_page_in(index)
            })
        };
        if abandoned {
            let _ = self.waiters.wake(self.id, index as u64, usize::MAX);
        }
        abandoned
    }

    /// Fail a page and wake every waiter with the failed state.
    pub fn fail_page(&self, index: u64, generation: u64) {
        let index = match usize::try_from(index) {
            Ok(index) => index,
            Err(_) => return,
        };
        let failed = {
            let mut state = self.state.lock();
            state.pages.as_mut().is_some_and(|pages| {
                pages.page_in_owner(index) == Some(generation) && pages.fail(index)
            })
        };
        if failed {
            let _ = self.waiters.wake(self.id, index as u64, usize::MAX);
        }
    }

    /// Mark a present page dirty.
    pub fn mark_dirty(&self, index: u64) {
        if let Ok(index) = usize::try_from(index) {
            let mut state = self.state.lock();
            if let Some(pages) = state.pages.as_mut() {
                let _ = pages.mark_dirty(index);
            }
        }
    }

    /// Record one writable shared PTE for the page.
    pub fn writable_alias_mapped(&self, index: u64) {
        if let Ok(index) = usize::try_from(index) {
            let mut state = self.state.lock();
            if let Some(pages) = state.pages.as_mut() {
                let _ = pages.writable_alias_mapped(index);
            }
        }
    }

    /// Drop one writable shared PTE for the page.
    pub fn writable_alias_unmapped(&self, index: u64) {
        if let Ok(index) = usize::try_from(index) {
            let mut state = self.state.lock();
            if let Some(pages) = state.pages.as_mut() {
                let _ = pages.writable_alias_unmapped(index);
            }
        }
    }

    /// Wait for the PageIn on `index` to reach a terminal state; `EIO` if it failed.
    ///
    /// The enqueue predicate is "an operation is still in flight", evaluated under the wait-queue
    /// lock after the state publisher has already released the state lock. A failure published
    /// before this waiter enqueues is therefore observed without sleeping, and one published
    /// after the waiter enqueued is delivered by the wake (NetBSD `uvm_page_unbusy` interlock).
    pub fn wait_page_in(&self, index: u64) -> Result<(), Errno> {
        let index = usize::try_from(index).map_err(|_| Errno::EINVAL)?;
        loop {
            let token = crate::sched::begin_block()?;
            let queued = match self.waiters.enqueue_if(self.id, index as u64, || {
                let state = self.state.lock();
                Ok(state
                    .pages
                    .as_ref()
                    .is_some_and(|pages| pages.page_in_pending(index)))
            }) {
                Ok(queued) => queued,
                Err(error) => {
                    crate::sched::end_block(token);
                    return Err(error);
                }
            };
            if queued {
                let _ = crate::sched::block_current();
            }
            crate::sched::end_block(token);
            let state = self.state.lock();
            let current = state
                .pages
                .as_ref()
                .map_or(Some(raven_pager::PageState::Present), |pages| {
                    pages.state(index)
                });
            drop(state);
            match current {
                Some(
                    raven_pager::PageState::Present
                    | raven_pager::PageState::Dirty
                    | raven_pager::PageState::Writing,
                ) => return Ok(()),
                Some(raven_pager::PageState::InFlight) => continue,
                _ => return Err(Errno::EIO),
            }
        }
    }

    /// Wait for the writeback on `index` to reach a terminal state.
    ///
    /// The waiter joins the generation that is in flight when it blocks and observes that
    /// generation's terminal result, never whichever retry happens to be current when it
    /// resumes. `Ok` means the joined operation published success (the page is clean or was
    /// re-dirtied by a racing store). `EIO` means the pager, transport or cancellation failed it.
    pub fn wait_page_out(&self, index: u64) -> Result<(), Errno> {
        let index = usize::try_from(index).map_err(|_| Errno::EINVAL)?;
        let mut joined: Option<u64> = None;
        loop {
            let token = match crate::sched::begin_block() {
                Ok(token) => token,
                Err(error) => {
                    if let Some(generation) = joined {
                        let mut state = self.state.lock();
                        if let Some(pages) = state.pages.as_mut() {
                            pages.abandon_page_out(index, generation);
                        }
                    }
                    return Err(error);
                }
            };
            // Join before enqueueing: a terminal publication between the join and the enqueue
            // is retained for this waiter, and the enqueue predicate then declines to sleep.
            let wait = {
                let mut state = self.state.lock();
                let Some(pages) = state.pages.as_mut() else {
                    crate::sched::end_block(token);
                    return Ok(());
                };
                match joined {
                    Some(generation) => pages.page_out_pending(index, generation),
                    None => match pages.join_page_out(index) {
                        raven_pager::PageOutJoin::Joined(generation) => {
                            joined = Some(generation);
                            true
                        }
                        raven_pager::PageOutJoin::Idle => pages.page_busy(index),
                        raven_pager::PageOutJoin::NoMemory => {
                            crate::sched::end_block(token);
                            return Err(Errno::ENOMEM);
                        }
                    },
                }
            };
            if wait {
                let queued = self.waiters.enqueue_if(self.id, index as u64, || {
                    let state = self.state.lock();
                    let Some(pages) = state.pages.as_ref() else {
                        return Ok(false);
                    };
                    match joined {
                        Some(generation) => Ok(pages.page_out_pending(index, generation)),
                        None => Ok(pages.page_busy(index)),
                    }
                });
                match queued {
                    Ok(true) => {
                        let _ = crate::sched::block_current();
                    }
                    Ok(false) => {}
                    Err(error) => {
                        crate::sched::end_block(token);
                        if let Some(generation) = joined {
                            let mut state = self.state.lock();
                            if let Some(pages) = state.pages.as_mut() {
                                pages.abandon_page_out(index, generation);
                            }
                        }
                        return Err(error);
                    }
                }
            }
            crate::sched::end_block(token);
            if let Some(generation) = joined {
                let observed = {
                    let mut state = self.state.lock();
                    state
                        .pages
                        .as_mut()
                        .and_then(|pages| pages.observe_page_out(index, generation))
                };
                match observed {
                    Some(failed) => return if failed { Err(Errno::EIO) } else { Ok(()) },
                    None => {
                        let mut state = self.state.lock();
                        let pending = state
                            .pages
                            .as_ref()
                            .is_some_and(|pages| pages.page_out_pending(index, generation));
                        if pending {
                            continue;
                        }
                        // A joined generation always retains its result until observed. Fail
                        // closed instead of spinning if that invariant is ever broken.
                        if let Some(pages) = state.pages.as_mut() {
                            pages.abandon_page_out(index, generation);
                        }
                        return Err(Errno::EIO);
                    }
                }
            }
            let current = {
                let state = self.state.lock();
                match state.pages.as_ref() {
                    Some(pages) => (pages.state(index), pages.writeback_failed(index)),
                    None => (Some(raven_pager::PageState::Present), false),
                }
            };
            match current.0 {
                Some(raven_pager::PageState::InFlight | raven_pager::PageState::Writing) => {
                    continue;
                }
                Some(raven_pager::PageState::Failed) => return Err(Errno::EIO),
                Some(raven_pager::PageState::Dirty) if current.1 => return Err(Errno::EIO),
                _ => return Ok(()),
            }
        }
    }

    /// Start writeback of a dirty page.
    pub fn begin_page_out(&self, index: u64) -> raven_pager::PageOut {
        let Ok(index) = usize::try_from(index) else {
            return raven_pager::PageOut::Clean;
        };
        let mut state = self.state.lock();
        match state.pages.as_mut() {
            Some(pages) => pages.begin_page_out(index),
            None => raven_pager::PageOut::Clean,
        }
    }

    /// Complete the writeback owned at `generation` and wake the page's waiters.
    pub fn page_out_done(&self, index: u64, generation: u64) -> bool {
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        let changed = {
            let mut state = self.state.lock();
            state
                .pages
                .as_mut()
                .is_some_and(|pages| pages.page_out_done(index, generation))
        };
        if changed {
            let _ = self.waiters.wake(self.id, index as u64, usize::MAX);
        }
        changed
    }

    /// Publish a failed writeback, leave the page dirty for a retry and wake its waiters.
    pub fn page_out_fail(&self, index: u64, generation: u64) -> bool {
        self.page_out_error(index, generation, false)
    }

    /// A cancelled or superseded owner still owes its waiters a terminal
    /// result, but the next last-use pass can retry the current contents.
    pub fn page_out_error(&self, index: u64, generation: u64, retry: bool) -> bool {
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        let changed = {
            let mut state = self.state.lock();
            state
                .pages
                .as_mut()
                .is_some_and(|pages| pages.page_out_error(index, generation, retry))
        };
        if changed {
            let _ = self.waiters.wake(self.id, index as u64, usize::MAX);
        }
        changed
    }

    /// Number of dirty pages (evidence).
    #[allow(dead_code)] // diagnostic API for the pager evidence
    pub fn dirty_pages(&self) -> usize {
        self.state
            .lock()
            .pages
            .as_ref()
            .map_or(0, raven_pager::PagerObject::dirty_pages)
    }

    /// Number of in-flight page requests (evidence).
    #[allow(dead_code)] // diagnostic API for the pager evidence
    pub fn in_flight(&self) -> usize {
        self.state
            .lock()
            .pages
            .as_ref()
            .map_or(0, raven_pager::PagerObject::in_flight)
    }

    /// Resident pager page records held by this object (S927 constructor-footprint evidence).
    pub fn pager_records(&self) -> usize {
        self.state
            .lock()
            .pages
            .as_ref()
            .map_or(0, raven_pager::PagerObject::records)
    }

    /// Heap bytes held by the resident pager page records (S927 evidence).
    pub fn pager_bytes(&self) -> usize {
        self.state
            .lock()
            .pages
            .as_ref()
            .map_or(0, raven_pager::PagerObject::heap_bytes)
    }

    /// Frame slots held by this object (S927 evidence).
    pub fn frame_slots(&self) -> usize {
        self.state.lock().frames.slots()
    }

    /// Heap bytes held by the frame-slot storage (S927 evidence).
    pub fn frame_slot_bytes(&self) -> usize {
        self.state.lock().frames.heap_bytes()
    }

    /// Page wait queue (the kernel's pager service publishes under it).
    pub fn page_waiters(&self) -> &crate::sched::wait::WaitQueue {
        &self.waiters
    }
}

impl Drop for MemObject {
    fn drop(&mut self) {
        if self.pager.is_some() {
            PAGER_OBJECTS.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
        }
        self.state.lock().frames.free();
    }
}

/// Live thread handles across all processes (S36 timeout-retention diagnostic).
pub fn thread_handles() -> u64 {
    let mut total = 0u64;
    for process in super::processes() {
        let handles = process.handles.lock();
        handles.for_each_live(|_, object, _, _| {
            if matches!(object, Object::Thread(_)) {
                total = total.saturating_add(1);
            }
        });
    }
    total
}

/// A device-memory window a driver can map (`MMIO_CREATE`). Immutable after creation.
pub struct MmioRegion {
    /// Physical start address (page aligned).
    phys: u64,
    /// Length in bytes (page multiple, non-zero).
    len: u64,
    /// Creation attributes; only 0 is defined today.
    attrs: u32,
}

/// Live MMIO windows (S69 cleanup evidence).
static LIVE_MMIO: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Number of live MMIO window objects across all processes.
pub fn live_mmio() -> u64 {
    LIVE_MMIO.load(core::sync::atomic::Ordering::Acquire)
}

impl MmioRegion {
    /// Construct a region. Callers must have validated the range.
    pub fn new(phys: u64, len: u64, attrs: u32) -> Self {
        LIVE_MMIO.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
        Self { phys, len, attrs }
    }

    /// Physical start address.
    pub const fn phys(&self) -> u64 {
        self.phys
    }

    /// Length in bytes.
    pub const fn len(&self) -> u64 {
        self.len
    }

    /// Creation attributes.
    #[allow(dead_code)] // Reported to drivers by later tickets.
    pub const fn attrs(&self) -> u32 {
        self.attrs
    }
}

impl Drop for MmioRegion {
    fn drop(&mut self) {
        LIVE_MMIO.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
    }
}

/// Objects a handle can refer to in S08.
#[allow(dead_code)] // Object access is used by later MAP/THREAD tickets; PID 1 only closes/dups now.
#[derive(Clone)]
pub enum Object {
    /// The process itself (well-known handle 0).
    Process(Arc<Process>),
    /// The boot initfs memory object (well-known handle 1).
    MemObjectInitfs,
    /// An anonymous memory object created by `MEMOBJ_CREATE`.
    Memory(Shared<MemObject>),
    /// Owner-only provider control created by `FILE_BACKING_CTL REGISTER`.
    ProviderCtl(Arc<crate::syscall::file_backing::ProviderCtl>),
    /// One exact file-range grant created by `FILE_BACKING_CTL GRANT`.
    FileMapGrant(Shared<crate::syscall::file_backing::FileMapGrant>),
    /// Root namespace placeholder (well-known handle 2).
    Namespace,
    /// A thread object (created by later tickets).
    Thread(Arc<Thread>),
    /// A wait-for-many event queue.
    EventQueue(Arc<EventQueue>),
    /// A monotonic timer event source.
    Timer(Arc<Timer>),
    /// A user-space doorbell event source.
    UserEvent(Arc<UserEvent>),
    /// The root device capability held by the first process (`Handle::ROOT_DEVICE`).
    RootDevice,
    /// A device-memory window created by `MMIO_CREATE`.
    MmioRegion(Arc<MmioRegion>),
    /// A read-only boot-time blob (`BOOT_BLOB`).
    BootBlob(Shared<MemObject>),
    /// A physically contiguous device buffer (`DMA_ALLOC`).
    DmaBuffer(Arc<DmaBuffer>),
    /// A device interrupt source (`IRQ_CREATE`).
    Irq(Arc<Irq>),
    /// An open scheme file.
    SchemeFile(Shared<SchemeFile>),
    /// A registered scheme server capability.
    SchemeServer(Arc<SchemeServer>),
    /// A server-side request handle returned by `RECV`.
    SchemeRequest(Shared<PendingRequest>),
    /// An owner-only mount control created by `MOUNT_CTL`.
    MountControl(Arc<crate::ipc::mount::MountControl>),
    /// One end of an in-kernel pipe (`PIPE`/`PIPE2`).
    Pipe(Arc<crate::process::pipe::PipeEnd>),
    /// One end of a kernel duplex endpoint pair (`DUPLEX_PAIR`).
    Duplex(Arc<crate::process::duplex::DuplexEnd>),
}

/// The kernel's handle table type.
pub type Table = HandleTable<Object>;

/// Live lineage nodes (S16 churn evidence).
pub fn lineage_nodes() -> u64 {
    raven_handles::live_lineage_nodes()
}

/// Count handles that still point at a torn-down process (S36b diagnostic).
///
/// Returns `(total, top_holder_pid, top_holder_count)`. A growing total while the pid registry is
/// flat means a long-lived process retains dead children through process handles.
pub fn dead_process_handles() -> (usize, u64, usize) {
    let mut total = 0usize;
    let mut top_pid = 0u64;
    let mut top_count = 0usize;
    for holder in crate::process::processes() {
        let mut count = 0usize;
        holder.handles.lock().for_each_live(|_, object, _, _| {
            if let Object::Process(target) = object
                && target.torn_down.load(core::sync::atomic::Ordering::Acquire)
            {
                count = count.saturating_add(1);
            }
        });
        total = total.saturating_add(count);
        if count > top_count {
            top_count = count;
            top_pid = holder.id;
        }
    }
    (total, top_pid, top_count)
}

/// Install the well-known handles 0, 1 and 2 (and 3 for the first process) in a fresh process.
///
/// Every process gets `READ|MAP|EXEC` on the initfs; only the first process (the spawner) also
/// gets `TRANSFER` and the `RootDevice` capability at `Handle::ROOT_DEVICE`. The initfs is an
/// immutable archive of the system binaries, so read-exec is not a write or data-exfiltration
/// capability; the old PID-1-only `EXEC` restriction made any non-PID-1 shell unable to spawn.
pub fn install_initial(
    table: &mut Table,
    process: &Arc<Process>,
    initfs_exec: bool,
) -> Result<(), Errno> {
    table.insert(Object::Process(Arc::clone(process)), Rights::ALL)?;
    let mut initfs = Rights::READ.union(Rights::MAP).union(Rights::EXEC);
    if initfs_exec {
        initfs = initfs.union(Rights::TRANSFER);
    }
    table.insert(Object::MemObjectInitfs, initfs)?;
    table.insert(Object::Namespace, Rights::READ)?;
    if initfs_exec {
        let root = Rights::ADMIN.union(Rights::DUP).union(Rights::TRANSFER);
        table.insert(Object::RootDevice, root)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "handle_ut.rs"]
mod tests;
