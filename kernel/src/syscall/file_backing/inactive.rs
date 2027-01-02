// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! NetBSD uvm_vnode.c and uvm_pdaemon.c at 36eddebcc36cb0775aa2962005b9c05419a6ff01:
//! separate active references from reclaimable file pages. The inode stays
//! pinned by the existing lease. The index owns no grant, OFD or process.
//! Lock order: provider index -> object or queue. Selection releases the
//! queue before taking the index. Final release runs outside both locks.

use super::{Arc, BackingCtl, CtlError, MemObject, Mutex, frame};
use crate::ipc::retirement::{Queue, Slot};
use crate::ipc::router::PagerSlot;
use crate::process::handle::ManagedBacking;
use alloc::sync::Weak;
use core::sync::atomic::{AtomicU64, Ordering};
use raven_kmem::Shared;
use raven_pager::index::SparseIndex;
use raven_pager::residency::Residency;

type Candidate = (u64, Weak<Mutex<Index>>, u64);
static INACTIVE: Mutex<Queue<Candidate>> = Mutex::new(Queue::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

pub(super) struct Resident {
    object: Shared<MemObject>,
    residency: Residency,
    cursor: usize,
    inactive: Slot,
    writeback: PagerSlot,
}

impl Drop for Resident {
    fn drop(&mut self) {
        INACTIVE.lock().release(self.inactive.take());
        self.object.remove_client_ref();
    }
}

pub(super) struct Index {
    pub table: BackingCtl,
    residents: SparseIndex<u64, Resident>,
    retain: bool,
}

impl Index {
    pub fn new(table: BackingCtl, retain: bool) -> Self {
        Self {
            table,
            residents: SparseIndex::new(),
            retain,
        }
    }

    pub fn contains(&self, id: u64) -> bool {
        self.residents.get(&id).is_some()
    }

    pub(super) fn footprint(&self) -> (usize, usize, usize) {
        let mut frames = 0usize;
        let mut bytes = 0usize;
        for resident in self.residents.values() {
            frames = frames.saturating_add(resident.object.frame_slots());
            bytes = bytes
                .saturating_add(resident.object.frame_slot_bytes())
                .saturating_add(resident.object.pager_bytes());
        }
        (self.table.len(), frames, bytes)
    }

    pub fn insert(&mut self, id: u64, object: Shared<MemObject>) -> Result<(), CtlError> {
        let server = object.pager_process().ok_or(CtlError::Stale)?;
        self.residents
            .reserve_entry()
            .map_err(|_| CtlError::NoMemory)?;
        let writeback = PagerSlot::reserve(&server).map_err(super::reservation_error)?;
        let inactive = INACTIVE.lock().reserve().map_err(|_| CtlError::NoMemory)?;
        object.add_client_ref();
        self.residents.insert_reserved(
            id,
            Resident {
                object,
                residency: Residency::new(self.retain),
                cursor: 0,
                inactive,
                writeback,
            },
        );
        Ok(())
    }

    pub fn acquire(&mut self, files: &Arc<Mutex<Self>>, id: u64) -> Result<FileBacking, CtlError> {
        let entry = self.table.lookup(id)?;
        if entry.poisoned {
            return Err(CtlError::Stale);
        }
        let file = self.residents.get_mut(&id).ok_or(CtlError::Stale)?;
        if file.residency.acquire()?.is_some() {
            INACTIVE.lock().withdraw(&file.inactive);
        }
        Ok(FileBacking {
            id,
            files: Arc::clone(files),
            object: file.object.clone(),
        })
    }

    pub fn revoke(&mut self) -> SparseIndex<u64, Resident> {
        self.table.revoke();
        core::mem::take(&mut self.residents)
    }

    pub fn forget(&mut self, id: u64) -> Result<Option<Resident>, CtlError> {
        match self.table.lookup(id) {
            Err(CtlError::Released) => return Ok(None),
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        let file = self.residents.get_mut(&id).ok_or(CtlError::Stale)?;
        Ok(
            if file.residency.forget() && !file.object.has_writable_pages() {
                self.retire(id)
            } else {
                None
            },
        )
    }

    fn retire(&mut self, id: u64) -> Option<Resident> {
        let lease = self.table.entry(id)?.lease;
        self.table.close(id).ok()?;
        self.table.release(id, lease).ok()?;
        self.residents.remove(&id)
    }

    fn detach(&mut self, files: &Arc<Mutex<Self>>, id: u64) -> Option<Detach> {
        let file = self.residents.get_mut(&id)?;
        if !file.residency.release() {
            return None;
        }
        // A dying process cannot wait for its pager. Keep the inode and
        // dirty data indexed even after unlink or a failed synchronous
        // write. Reuse the provider receive path as the work list.
        if file.object.has_writable_pages() {
            if self.table.entry(id).is_some_and(|entry| !entry.poisoned)
                && file.object.next_writeback(file.cursor).is_some()
                && file.residency.queue_writeback()
            {
                let server = file.object.pager_process()?;
                crate::ipc::router::defer_pager_writeback(&server, &file.writeback, &file.object);
                return Some(Detach::Writeback(server));
            }
            return None;
        }
        if self.retain
            && self.table.entry(id).is_some_and(|entry| !entry.poisoned)
            && file.object.inactive_clean()
            && let Ok(ticket) =
                NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            && file.residency.park(ticket)
        {
            INACTIVE
                .lock()
                .push(&file.inactive, (ticket, Arc::downgrade(files), id));
            return None;
        }
        self.retire(id).map(Detach::Release)
    }
}

enum Detach {
    Release(Resident),
    Writeback(Arc<crate::process::Process>),
}

/// Revalidate the queued weak reference and select one page on the shallow
/// RECV stack. Its active use keeps the object out of both queues until
/// completion. A delayed notice cannot operate on a reused inode.
pub(crate) fn take_writeback(
    object: &Shared<MemObject>,
) -> Option<(
    raven_pager::managed::ManagedPacket,
    super::ManagedPageRequest,
)> {
    let identity = object.managed()?;
    let ctl = identity.registration.upgrade()?;
    let id = identity.backing;
    let (backing, page, seq, size) = {
        let mut files = ctl.files.lock();
        let file = files.residents.get_mut(&id)?;
        if !Shared::ptr_eq(object, &file.object) || !file.residency.take_writeback() {
            return None;
        }
        let page = object.next_writeback(file.cursor)?;
        file.cursor = page.saturating_add(1);
        let entry = files.table.lookup(id).ok()?;
        let backing = files.acquire(&ctl.files, id).ok()?;
        (backing, page as u64, entry.seq, entry.size)
    };
    let raven_pager::PageOut::Send(generation) = object.begin_page_out(page) else {
        return None;
    };
    let packet =
        raven_pager::managed::ManagedPacket::page_out(identity.key, id, seq, page, identity.lease);
    object.add_client_ref();
    Some((
        packet,
        super::ManagedPageRequest {
            backing,
            page,
            op: packet.op,
            seq,
            generation,
            size,
            pages: 1,
            transfer: super::Transfer::Empty,
        },
    ))
}

/// One active use of the indexed backing. A transaction keeps this through
/// FINISH, including publication. The provider index never owns a FileBacking.
pub struct FileBacking {
    pub(super) id: u64,
    pub(super) files: Arc<Mutex<Index>>,
    pub(super) object: Shared<MemObject>,
}

impl FileBacking {
    /// The shared file page object.
    pub fn object(&self) -> &Shared<MemObject> {
        &self.object
    }

    pub(super) fn seq(&self) -> Option<u64> {
        self.object.managed().map(|m| m.seq)
    }

    pub(crate) fn validate_read(&self, seq: u64) -> Result<(), CtlError> {
        let index = self.files.lock();
        let managed = self.object.managed().ok_or(CtlError::Stale)?;
        index.table.validate_page(
            self.id,
            managed.key,
            managed.lease,
            seq,
            self.object.content_size(),
        )
    }

    pub(crate) fn exec_generation(&self, held: ManagedBacking, size: u64) -> Result<u64, CtlError> {
        let index = self.files.lock();
        let entry = index.table.lookup(self.id)?;
        if entry.auth_pending {
            return Err(CtlError::Busy);
        }
        index
            .table
            .validate_page(self.id, held.key, held.lease, held.seq, size)?;
        Ok(entry.auth_seq)
    }

    pub(super) fn publish(&self, index: &Index, seq: u64) -> Result<(), CtlError> {
        let entry = index.table.lookup(self.id)?;
        if entry.seq != seq {
            return Err(CtlError::Stale);
        }
        let mut managed = self.object.managed().ok_or(CtlError::Stale)?;
        managed.seq = seq;
        self.object.set_content_size(entry.size);
        self.object.set_managed(managed);
        Ok(())
    }
}

impl Drop for FileBacking {
    fn drop(&mut self) {
        let work = self.files.lock().detach(&self.files, self.id);
        match work {
            Some(Detach::Release(resident)) => drop(resident),
            Some(Detach::Writeback(server)) => crate::ipc::router::notify_pager(&server),
            None => {}
        }
    }
}

/// Process at most one allocator drain batch per return to userspace.
/// This path needs no user I/O. A concurrent reactivation cancels the
/// ticket. A pinned frame is returned by its last unpin, never here.
#[inline]
pub(crate) fn reclaim() {
    if frame::reclaim_requested() {
        scan();
    }
}

#[cold]
fn scan() {
    let Some((free, target)) = frame::reclaim_target() else {
        return;
    };
    let candidate = INACTIVE.lock().iter().next().cloned();
    let Some((ticket, owner, id)) = candidate else {
        return;
    };
    let Some(files) = owner.upgrade() else {
        return;
    };
    let mut frames = [frame::PhysAddr(0); frame::DRAIN_BATCH];
    let want = frames.len().min(target.saturating_sub(free) as usize);
    let mut index = files.lock();
    let Some(file) = index.residents.get(&id) else {
        return;
    };
    if file.residency.ticket() != Some(ticket) {
        return;
    }
    let object = file.object.id();
    let Some(batch) = frames.get_mut(..want) else {
        return;
    };
    let count = file.object.reclaim_inactive(batch);
    let left = file.object.frame_slots();
    let retired = if left == 0 { index.retire(id) } else { None };
    drop(index);
    drop(retired);
    let mut immediate = 0usize;
    for i in 0..count {
        if let Some(physical) = frames.get(i)
            && !frame::defer_pinned_free(physical.0)
        {
            frames.swap(i, immediate);
            immediate = immediate.saturating_add(1);
        }
    }
    let result = frame::free_batch(frames.get(..immediate).unwrap_or_default());
    if !result.rejected.is_empty() {
        crate::memory::table_retire::quarantine_rejected_frames(result.rejected);
    }
    let freed = result.freed;
    if crate::memory::uspace::trace_file_leaves() {
        crate::kprintln!(
            "file-reclaim: object={object} freed={freed} left={left} free={free} target={target}"
        );
    }
    if count > 0 && free.saturating_add(freed as u64) < target && !INACTIVE.lock().is_empty() {
        frame::request_reclaim();
    }
}
