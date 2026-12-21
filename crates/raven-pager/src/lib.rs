// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure pager state and packet model.
//!
//! The kernel owns the frames and the page tables; this crate owns the page state machine and the
//! bounded `PageIn`/`PageOut` payload that the kernel and the pager server exchange over the
//! existing scheme `CALL` opcode. It has no kernel or allocator dependencies beyond `alloc`.
//!
//! The completion rules are ported from the BSD VM donors named in the ticket: FreeBSD
//! `sys/vm/vm_object.c` (`vm_object_page_clean`/`vm_object_sync`, BSD-3-Clause AND MIT-CMU) for
//! the busy/retry clean and write-removal ordering, and NetBSD `sys/uvm/uvm_fault.c`
//! (`uvm_fault_lower_io`) and `sys/uvm/uvm_page.c` (`uvm_page_unbusy`/`uvm_pagewait`, per-file
//! two-/three-condition BSD) for the terminal fault-I/O distinction and the wake under the page
//! interlock. The Rust page records, generations and pager IPC are Raven-specific adaptations.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod backing;
pub mod file_backing_ctl;
pub mod index;
pub mod managed;
pub mod residency;

use alloc::vec::Vec;

/// Page size used by the model.
pub const PAGE_SIZE: usize = 4096;
/// `PagerPacket` wire size.
pub const PACKET_SIZE: usize = 32;
/// Pager packet magic (`P17\0`).
pub const MAGIC: u32 = 0x5031_3700;
/// `PagerPacket` kind: kernel asks for one page.
pub const PAGE_IN: u16 = 1;
/// `PagerPacket` kind: kernel asks the pager to write one dirty page back.
pub const PAGE_OUT: u16 = 2;

/// State of one page in a pager-backed object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageState {
    /// No frame; the first fault must ask the pager.
    Absent,
    /// A PageIn request is in flight; further faults wait on the page queue.
    InFlight,
    /// The frame is present and clean.
    Present,
    /// The frame is present and needs writeback.
    Dirty,
    /// A PageOut request is in flight.
    Writing,
    /// The pager failed the page; waiters are woken with EIO.
    Failed,
}

/// One page's state and the counters that make an operation terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PageRecord {
    state: PageState,
    /// Advanced by every store. A writeback captures this value when it starts.
    dirty_generation: u64,
    /// Object-wide operation id. Fills and writebacks are mutually exclusive.
    io_generation: u64,
    /// Dirty generation captured by the current writeback.
    write_capture: u64,
    /// Terminal result of the last writeback: true when the pager failed it.
    write_failed: bool,
    /// Writable shared PTEs that can store into this page without another dirty hook. A revoked
    /// alias stays counted until its cross-CPU invalidation is confirmed, so this counter also
    /// guards the clean transition against an unconfirmed write revocation.
    writable_aliases: u32,
    /// Waiters that joined the in-flight writeback and have not observed it yet.
    write_joiners: u32,
    /// Terminal results retained until every joined waiter has observed them.
    write_results: Vec<RetainedWrite>,
}

/// One completed writeback result that joined waiters have not observed yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RetainedWrite {
    generation: u64,
    failed: bool,
    joiners: u32,
}

impl PageRecord {
    fn absent() -> Self {
        Self {
            state: PageState::Absent,
            dirty_generation: 0,
            io_generation: 0,
            write_capture: 0,
            write_failed: false,
            writable_aliases: 0,
            write_joiners: 0,
            write_results: Vec::new(),
        }
    }

    /// Retain the terminal result of the generation that just completed for its waiters.
    fn retain_write(&mut self, failed: bool) {
        let joiners = core::mem::take(&mut self.write_joiners);
        if joiners == 0 {
            return;
        }
        // Every joiner reserved one slot in `join_page_out`, so this push cannot allocate.
        self.write_results.push(RetainedWrite {
            generation: self.io_generation,
            failed,
            joiners,
        });
    }

    /// Release one join of `generation`; drop the result when the last waiter observed it.
    fn release_write(&mut self, generation: u64) {
        if let Some(index) = self
            .write_results
            .iter()
            .position(|result| result.generation == generation)
        {
            self.write_results[index].joiners = self.write_results[index].joiners.saturating_sub(1);
            if self.write_results[index].joiners == 0 {
                self.write_results.remove(index);
            }
        }
    }
}

/// What a fault should do after [`PagerObject::begin_page_in`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageIn {
    /// The page is (or became) usable; map it.
    Present,
    /// Another fault already sent the request; wait on the page queue.
    Wait,
    /// This fault owns the request; send one PageIn and wait.
    Send,
    /// The page failed; report `EIO`.
    Failed,
}

/// What an unmap/writeback path should do after [`PagerObject::begin_page_out`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageOut {
    /// There is no fresh operation id. Leave the data dirty.
    Exhausted,
    /// Nothing to write back.
    Clean,
    /// A PageIn or another PageOut is in flight; wait for it, then re-check.
    Wait,
    /// This caller owns the writeback for this dirty generation.
    Send(u64),
}

/// What a caller that waits on a page did in [`PagerObject::join_page_out`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageOutJoin {
    /// No writeback is in flight; the caller evaluates the page state itself.
    Idle,
    /// The caller joined the in-flight writeback generation.
    Joined(u64),
    /// The retained-result storage could not grow; the caller reports `ENOMEM`.
    NoMemory,
}

/// Why [`PagerObject::supply`] refused a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupplyError {
    /// The page index is outside the object.
    OutOfRange,
    /// The page is not absent or in flight; the supply is a duplicate or a stale reply.
    NotServable,
    /// The resident-page index could not grow.
    NoMemory,
}

/// One pager-backed object's resident page table.
///
/// Only a page that holds state (in flight, failed, resident or dirty) owns a record, so an
/// untouched lazy object costs no page storage at all. The record array is sorted by page index
/// and looked up with a binary search: this is the resident-page lookup seam of NetBSD
/// `uvm_pagelookup` (`sys/uvm/uvm_page.c`, revision `36eddebcc36cb0775aa2962005b9c05419a6ff01`),
/// which returns no page for an offset that was never populated. The donor indexes its object with
/// a radix tree; Raven keeps a flat sorted array because every grow here must fail cleanly through
/// `try_reserve` instead of aborting the kernel.
pub struct PagerObject {
    len: usize,
    /// Never restart numbering when a sparse record is reclaimed or truncated.
    generation: u64,
    records: Vec<(usize, PageRecord)>,
}

impl PagerObject {
    /// Create an object with `pages` absent pages.
    ///
    /// No record storage is reserved: a page gets a record on its first pager operation, so a
    /// 1 GiB lazy object allocates no per-page metadata before first touch.
    pub fn new(pages: usize) -> Option<Self> {
        if pages == 0 {
            return None;
        }
        Some(Self {
            len: pages,
            generation: 0,
            records: Vec::new(),
        })
    }

    /// Number of pages.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Extend the lazy reservation without allocating pages or changing their state.
    pub fn reserve_pages(&mut self, pages: usize) {
        self.len = self.len.max(pages);
    }

    /// True when the object has no pages (never constructed by the kernel).
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Resident page records held by this object (S927 constructor-footprint evidence).
    pub fn records(&self) -> usize {
        self.records.len()
    }

    /// A text grant must not race outstanding stores or writeback, including
    /// aliases awaiting a remote TLB invalidation after their final unmap.
    pub fn has_writable_pages(&self) -> bool {
        self.records.iter().any(|(_, page)| {
            page.writable_aliases != 0
                || matches!(page.state, PageState::Dirty | PageState::Writing)
        })
    }

    /// Find a dirty page safe to send without a live mapping. Continue in
    /// offset order, then wrap once for pages dirtied behind the cursor.
    /// A failed write is preserved for explicit retry, never busy-looped.
    pub fn next_writeback(&self, cursor: usize) -> Option<usize> {
        // A retired id must never be reused. No background pass can
        // succeed after exhaustion; explicit sync reports EOVERFLOW.
        self.generation.checked_add(1)?;
        let at = self.records.partition_point(|(page, _)| *page < cursor);
        let (before, after) = self.records.split_at(at);
        after.iter().chain(before).find_map(|(page, record)| {
            (record.state == PageState::Dirty
                && record.writable_aliases == 0
                && !record.write_failed)
                .then_some(*page)
        })
    }

    /// Only complete clean objects can enter the inactive queue. Never let
    /// an outstanding join, a revoked alias or failed I/O survive as a hit.
    pub fn inactive_clean(&self) -> bool {
        !self.records.is_empty()
            && self.records.iter().all(|(_, p)| {
                p.state == PageState::Present
                    && p.writable_aliases == 0
                    && !p.write_failed
                    && p.write_joiners == 0
                    && p.write_results.is_empty()
            })
    }

    /// Pop in reverse file-offset order so bounded scans never shift the
    /// entire sparse vector. The caller also owns the inactive object lock.
    pub fn reclaim_last(&mut self, index: usize) -> bool {
        let Some((page, p)) = self.records.last() else {
            return false;
        };
        if *page != index
            || p.state != PageState::Present
            || p.writable_aliases != 0
            || p.write_failed
            || p.write_joiners != 0
            || !p.write_results.is_empty()
        {
            return false;
        }
        self.records.pop();
        true
    }

    /// Heap bytes held by the resident page records (S927 constructor-footprint evidence).
    pub fn heap_bytes(&self) -> usize {
        self.records.capacity() * core::mem::size_of::<(usize, PageRecord)>()
    }

    /// Sorted position of `page`'s record: `Ok` when resident, `Err` with the insertion point.
    fn position(&self, page: usize) -> Result<usize, usize> {
        self.records
            .binary_search_by_key(&page, |(index, _)| *index)
    }

    /// Resident record of `page`.
    fn record(&self, page: usize) -> Option<&PageRecord> {
        let position = self.position(page).ok()?;
        self.records.get(position).map(|(_, record)| record)
    }

    /// Resident record of `page`, if the page holds state.
    fn record_mut(&mut self, page: usize) -> Option<&mut PageRecord> {
        let position = self.position(page).ok()?;
        self.records.get_mut(position).map(|(_, record)| record)
    }

    /// Resident record of `page`, inserting an absent record when the page holds none.
    ///
    /// `None` means the page is outside the object or the record array cannot grow. A pager
    /// operation that cannot record its state must fail instead of running untracked.
    fn record_or_insert(&mut self, page: usize) -> Option<&mut PageRecord> {
        let position = match self.position(page) {
            Ok(position) => position,
            Err(position) => {
                if page >= self.len {
                    return None;
                }
                self.records.try_reserve(1).ok()?;
                self.records.insert(position, (page, PageRecord::absent()));
                position
            }
        };
        self.records.get_mut(position).map(|(_, record)| record)
    }

    /// State of `page`, or `None` for an out-of-range index.
    pub fn state(&self, page: usize) -> Option<PageState> {
        if page >= self.len {
            return None;
        }
        Some(
            self.record(page)
                .map_or(PageState::Absent, |record| record.state),
        )
    }

    /// True when the page can be mapped now (present/dirty/writing).
    pub fn ready(&self, page: usize) -> bool {
        matches!(
            self.state(page),
            Some(PageState::Present | PageState::Dirty | PageState::Writing)
        )
    }

    /// True while a PageIn is in flight and a newly arriving fault must join it.
    ///
    /// A failed page is terminal: the fault reports `EIO` and never enqueues. This is the
    /// NetBSD `uvm_fault_lower_io` terminal-I/O distinction; the page-busy predicate, not the
    /// readiness predicate, decides whether a fault sleeps.
    pub fn page_in_pending(&self, page: usize) -> bool {
        self.state(page) == Some(PageState::InFlight)
    }

    /// The exact pending fill, including across remove/reinsert of a page.
    pub fn page_in_owner(&self, page: usize) -> Option<u64> {
        self.record(page)
            .filter(|p| p.state == PageState::InFlight)
            .map(|p| p.io_generation)
    }

    /// True while a PageOut owns the page.
    pub fn writeback_pending(&self, page: usize) -> bool {
        self.state(page) == Some(PageState::Writing)
    }

    /// True while either pager operation is in flight. A caller that joined the page must be
    /// woken by the terminal publication of whichever operation it joined.
    pub fn page_busy(&self, page: usize) -> bool {
        matches!(
            self.state(page),
            Some(PageState::InFlight | PageState::Writing)
        )
    }

    /// Terminal result of the last writeback: true when the pager failed it.
    pub fn writeback_failed(&self, page: usize) -> bool {
        self.record(page).is_some_and(|record| record.write_failed)
    }

    /// Join the writeback that is in flight on `page`, returning the generation this waiter is
    /// bound to. A caller that finds no writeback in flight evaluates the page state itself.
    ///
    /// The slot for this generation's terminal result is reserved here, so the publisher never
    /// allocates while it holds the state lock.
    pub fn join_page_out(&mut self, page: usize) -> PageOutJoin {
        let Some(record) = self.record_mut(page) else {
            return PageOutJoin::Idle;
        };
        if record.state != PageState::Writing {
            return PageOutJoin::Idle;
        }
        if record.write_results.try_reserve(1).is_err() {
            return PageOutJoin::NoMemory;
        }
        record.write_joiners = record.write_joiners.saturating_add(1);
        PageOutJoin::Joined(record.io_generation)
    }

    /// True while the writeback joined as `generation` is still in flight.
    pub fn page_out_pending(&self, page: usize, generation: u64) -> bool {
        self.record(page).is_some_and(|record| {
            record.state == PageState::Writing && record.io_generation == generation
        })
    }

    /// Terminal result of the writeback `generation` a waiter joined: `Some(true)` when the
    /// pager failed it, `None` while it is still in flight.
    ///
    /// The result belongs to the joined operation, so a retry that started after the join (and
    /// even completed) cannot change what this waiter observes.
    pub fn observe_page_out(&mut self, page: usize, generation: u64) -> Option<bool> {
        let record = self.record_mut(page)?;
        if record.state == PageState::Writing && record.io_generation == generation {
            return None;
        }
        let index = record
            .write_results
            .iter()
            .position(|result| result.generation == generation)?;
        let failed = record.write_results[index].failed;
        record.release_write(generation);
        Some(failed)
    }

    /// Release a join without observing its result (a waiter that exits or is cancelled).
    pub fn abandon_page_out(&mut self, page: usize, generation: u64) {
        let Some(record) = self.record_mut(page) else {
            return;
        };
        if record.state == PageState::Writing && record.io_generation == generation {
            record.write_joiners = record.write_joiners.saturating_sub(1);
        } else {
            record.release_write(generation);
        }
    }

    /// Number of terminal writeback results retained for joined waiters.
    pub fn writeback_results(&self, page: usize) -> usize {
        self.record(page)
            .map_or(0, |record| record.write_results.len())
    }

    /// Mark a fault's page. The first fault becomes the PageIn owner; later faults wait.
    ///
    /// A fault whose resident record cannot be created fails rather than runs untracked; the page
    /// stays absent and the next fault retries.
    pub fn begin_page_in(&mut self, page: usize) -> PageIn {
        match self.state(page) {
            Some(PageState::Present | PageState::Dirty | PageState::Writing) => PageIn::Present,
            Some(PageState::InFlight) => PageIn::Wait,
            Some(PageState::Failed) => PageIn::Failed,
            Some(PageState::Absent) => {
                let Some(generation) = self.generation.checked_add(1) else {
                    return PageIn::Failed;
                };
                let Some(record) = self.record_or_insert(page) else {
                    return PageIn::Failed;
                };
                record.io_generation = generation;
                record.state = PageState::InFlight;
                self.generation = generation;
                PageIn::Send
            }
            None => PageIn::Failed,
        }
    }

    /// Reserve a demand page and an optional forward run under one object
    /// lock. Stop at any resident, failed or in-flight neighbor. Consecutive
    /// pages reserved here receive consecutive object I/O generations.
    pub fn begin_page_in_run(&mut self, page: usize, limit: u8) -> (PageIn, u64, u8) {
        let action = self.begin_page_in(page);
        if action != PageIn::Send {
            return (action, 0, 0);
        }
        let first = self.generation;
        let mut pages = 1u8;
        for offset in 1..limit.min(managed::MAX_FILL_PAGES) {
            let Some(neighbor) = page.checked_add(usize::from(offset)) else {
                break;
            };
            if self.begin_page_in(neighbor) != PageIn::Send {
                break;
            }
            pages += 1;
        }
        (action, first, pages)
    }

    /// Complete a supply. Only an absent/in-flight page can be supplied; a late supply after a
    /// failure is ignored so a failed fault cannot be revived by a racing pager.
    pub fn supply(&mut self, page: usize) -> Result<(), SupplyError> {
        if self.state(page).is_none() {
            return Err(SupplyError::OutOfRange);
        }
        match self.state(page) {
            Some(PageState::Absent | PageState::InFlight) => {}
            _ => return Err(SupplyError::NotServable),
        }
        let Some(record) = self.record_or_insert(page) else {
            return Err(SupplyError::NoMemory);
        };
        record.state = PageState::Present;
        Ok(())
    }

    /// First resident page after `page`, if any.
    pub fn next_resident(&self, page: usize) -> Option<usize> {
        self.records
            .iter()
            .find(|(index, record)| {
                *index > page
                    && matches!(
                        record.state,
                        PageState::Present | PageState::Dirty | PageState::Writing
                    )
            })
            .map(|(index, _)| *index)
    }

    /// Drop resident records at or above `first` after a committed shrink.
    ///
    /// The object length is unchanged: a later grow may fault these pages again and the provider
    /// decides EOF at that time. Only the stale resident state is removed.
    pub fn truncate_from(&mut self, first: usize) {
        self.records.retain_mut(|(page, record)| {
            if *page < first {
                return true;
            }
            if record.state == PageState::Writing {
                record.retain_write(true);
            }
            if record.write_results.is_empty() {
                return false;
            }
            // Old waiters still own their terminal result; a fresh fill
            // after re-extension receives an independent operation id.
            record.state = PageState::Absent;
            record.writable_aliases = 0;
            record.write_failed = false;
            true
        });
    }

    /// Abandon an in-flight PageIn after the initiating client died.
    ///
    /// The page is needed by other waiters; clearing the in-flight state lets them issue a new
    /// request instead of observing a terminal failure. Returns true when a request was abandoned.
    pub fn abandon_page_in(&mut self, page: usize) -> bool {
        let Ok(position) = self.position(page) else {
            return false;
        };
        let record = &mut self.records[position].1;
        if record.state != PageState::InFlight {
            return false;
        }
        if record.write_results.is_empty() {
            self.records.remove(position);
        } else {
            // A joined writeback may still hold its result across a
            // truncate followed by this cancelled fill of the same page.
            record.state = PageState::Absent;
        }
        true
    }

    /// Fail a page; every waiter will observe `Failed` and report `EIO`.
    pub fn fail(&mut self, page: usize) -> bool {
        if !matches!(
            self.state(page),
            Some(PageState::Absent | PageState::InFlight)
        ) {
            return false;
        }
        let Some(record) = self.record_or_insert(page) else {
            return false;
        };
        record.state = PageState::Failed;
        true
    }

    /// Mark a page dirty. A store during a PageOut keeps the page dirty: the current writeback
    /// may have captured older bytes, and the completion must observe the newer generation.
    pub fn mark_dirty(&mut self, page: usize) -> bool {
        let Some(record) = self.record_mut(page) else {
            return false;
        };
        match record.state {
            PageState::Present => {
                record.dirty_generation = record.dirty_generation.wrapping_add(1);
                record.state = PageState::Dirty;
                true
            }
            PageState::Dirty | PageState::Writing => {
                // A store during writeback stays in `Writing`: the current owner keeps the page
                // and only its terminal publication may end the operation. The newer generation
                // makes the completion leave the page dirty.
                record.dirty_generation = record.dirty_generation.wrapping_add(1);
                true
            }
            _ => false,
        }
    }

    /// Record one writable shared PTE that can store into `page` without another dirty hook.
    pub fn writable_alias_mapped(&mut self, page: usize) -> bool {
        let Some(record) = self.record_mut(page) else {
            return false;
        };
        record.writable_aliases = record.writable_aliases.saturating_add(1);
        true
    }

    /// Drop one writable shared PTE (unmapped or made read-only by `protect`).
    pub fn writable_alias_unmapped(&mut self, page: usize) -> bool {
        let Some(record) = self.record_mut(page) else {
            return false;
        };
        if record.writable_aliases == 0 {
            return false;
        }
        record.writable_aliases -= 1;
        true
    }

    /// Keep one writable alias counted while its cross-CPU invalidation is unconfirmed.
    ///
    /// The PTE has been made read-only, but a remote TLB can still hold the writable translation
    /// and store through it unseen. Only [`Self::revocation_confirmed`] may drop the alias, so a
    /// completed writeback leaves the page dirty until the acknowledgement arrives.
    pub fn writable_alias_revoked(&mut self, page: usize) -> bool {
        self.record(page)
            .is_some_and(|record| record.writable_aliases > 0)
    }

    /// Confirm the cross-CPU invalidation of one revoked writable alias.
    pub fn revocation_confirmed(&mut self, page: usize) -> bool {
        self.writable_alias_unmapped(page)
    }

    /// Start writeback of a dirty page and return the generation this owner must present when
    /// it completes. Only one owner exists per page; every other caller waits.
    pub fn begin_page_out(&mut self, page: usize) -> PageOut {
        let next = self.generation.checked_add(1);
        let Some(record) = self.record_mut(page) else {
            return PageOut::Clean;
        };
        match record.state {
            PageState::Present | PageState::Absent | PageState::Failed => PageOut::Clean,
            PageState::Writing | PageState::InFlight => PageOut::Wait,
            PageState::Dirty => {
                let Some(next) = next else {
                    return PageOut::Exhausted;
                };
                record.state = PageState::Writing;
                record.io_generation = next;
                record.write_capture = record.dirty_generation;
                record.write_failed = false;
                self.generation = next;
                PageOut::Send(next)
            }
        }
    }

    /// Complete a writeback owned at `generation`.
    ///
    /// An old reply cannot complete a newer operation: the state and generation must both match.
    /// The page becomes clean only when no write raced the writeback and no writable alias can
    /// still store through an existing PTE unseen. A revoked alias stays counted until the
    /// cross-CPU invalidation is confirmed, so this also covers an unconfirmed write revocation.
    pub fn page_out_done(&mut self, page: usize, generation: u64) -> bool {
        let Some(record) = self.record_mut(page) else {
            return false;
        };
        if record.state != PageState::Writing || record.io_generation != generation {
            return false;
        }
        record.retain_write(false);
        record.write_failed = false;
        // Clean only when no store raced this writeback and no writable alias can still store
        // through an existing PTE unseen. A revoked alias stays counted until its invalidation is
        // confirmed. Otherwise the page stays dirty for the next sync.
        record.state =
            if record.dirty_generation == record.write_capture && record.writable_aliases == 0 {
                PageState::Present
            } else {
                PageState::Dirty
            };
        true
    }

    /// A failed writeback leaves the page dirty for a later retry.
    pub fn page_out_fail(&mut self, page: usize, generation: u64) -> bool {
        self.page_out_error(page, generation, false)
    }

    /// A cancellation or a superseded request did not attempt the current
    /// storage generation. Fail its joiners, but allow a fresh dirty pass.
    pub fn page_out_error(&mut self, page: usize, generation: u64, retry: bool) -> bool {
        let Some(record) = self.record_mut(page) else {
            return false;
        };
        if record.state != PageState::Writing || record.io_generation != generation {
            return false;
        }
        record.retain_write(true);
        record.write_failed = !retry;
        record.state = PageState::Dirty;
        true
    }

    /// Number of dirty pages.
    pub fn dirty_pages(&self) -> usize {
        self.records
            .iter()
            .filter(|(_, record)| record.state == PageState::Dirty)
            .count()
    }

    /// Number of pages with a PageIn or PageOut request in flight.
    pub fn in_flight(&self) -> usize {
        self.records
            .iter()
            .filter(|(_, record)| matches!(record.state, PageState::InFlight | PageState::Writing))
            .count()
    }
}

/// Why a `PagerPacket` was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketError {
    /// The buffer is shorter than [`PACKET_SIZE`].
    TooShort,
    /// The magic does not match [`MAGIC`].
    BadMagic,
    /// The kind is not `PAGE_IN` or `PAGE_OUT`.
    BadKind,
    /// A reserved field is non-zero.
    BadReserved,
    /// The offset is not page-aligned, or the length is not one page.
    BadRange,
}

/// The bounded PageIn/PageOut payload carried in a scheme `CALL` packet's inline data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagerPacket {
    /// [`MAGIC`].
    pub magic: u32,
    /// [`PAGE_IN`] or [`PAGE_OUT`].
    pub kind: u16,
    /// Must be zero.
    pub reserved: u16,
    /// The pager's object handle value (its key from `MEMOBJ_CREATE`).
    pub object: u32,
    /// Must be zero.
    pub reserved2: u32,
    /// Byte offset inside the object (page-aligned).
    pub offset: u64,
    /// Length in bytes (one page).
    pub len: u64,
}

impl PagerPacket {
    /// Build a PageIn request for `page * PAGE_SIZE`.
    pub fn page_in(object: u32, offset: u64) -> Self {
        Self {
            magic: MAGIC,
            kind: PAGE_IN,
            reserved: 0,
            object,
            reserved2: 0,
            offset,
            len: PAGE_SIZE as u64,
        }
    }

    /// Build a PageOut request for `page * PAGE_SIZE`.
    pub fn page_out(object: u32, offset: u64) -> Self {
        Self {
            magic: MAGIC,
            kind: PAGE_OUT,
            reserved: 0,
            object,
            reserved2: 0,
            offset,
            len: PAGE_SIZE as u64,
        }
    }

    /// Encode into `output`; the first [`PACKET_SIZE`] bytes are written.
    pub fn encode(&self, output: &mut [u8]) -> Result<(), PacketError> {
        if output.len() < PACKET_SIZE {
            return Err(PacketError::TooShort);
        }
        output[0..4].copy_from_slice(&self.magic.to_le_bytes());
        output[4..6].copy_from_slice(&self.kind.to_le_bytes());
        output[6..8].copy_from_slice(&self.reserved.to_le_bytes());
        output[8..12].copy_from_slice(&self.object.to_le_bytes());
        output[12..16].copy_from_slice(&self.reserved2.to_le_bytes());
        output[16..24].copy_from_slice(&self.offset.to_le_bytes());
        output[24..32].copy_from_slice(&self.len.to_le_bytes());
        Ok(())
    }

    /// Decode and validate a packet.
    pub fn decode(input: &[u8]) -> Result<Self, PacketError> {
        if input.len() < PACKET_SIZE {
            return Err(PacketError::TooShort);
        }
        let magic = u32::from_le_bytes(input[0..4].try_into().map_err(|_| PacketError::TooShort)?);
        if magic != MAGIC {
            return Err(PacketError::BadMagic);
        }
        let kind = u16::from_le_bytes(input[4..6].try_into().map_err(|_| PacketError::TooShort)?);
        if kind != PAGE_IN && kind != PAGE_OUT {
            return Err(PacketError::BadKind);
        }
        let reserved =
            u16::from_le_bytes(input[6..8].try_into().map_err(|_| PacketError::TooShort)?);
        let object =
            u32::from_le_bytes(input[8..12].try_into().map_err(|_| PacketError::TooShort)?);
        let reserved2 = u32::from_le_bytes(
            input[12..16]
                .try_into()
                .map_err(|_| PacketError::TooShort)?,
        );
        let offset = u64::from_le_bytes(
            input[16..24]
                .try_into()
                .map_err(|_| PacketError::TooShort)?,
        );
        let len = u64::from_le_bytes(
            input[24..32]
                .try_into()
                .map_err(|_| PacketError::TooShort)?,
        );
        if reserved != 0 || reserved2 != 0 {
            return Err(PacketError::BadReserved);
        }
        if !offset.is_multiple_of(PAGE_SIZE as u64) || len != PAGE_SIZE as u64 {
            return Err(PacketError::BadRange);
        }
        Ok(Self {
            magic,
            kind,
            reserved,
            object,
            reserved2,
            offset,
            len,
        })
    }
}

/// What a completed PageIn may do to the faulting virtual page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionAction {
    /// Install the supplied frame, or protect the PTE that already maps it.
    Install,
    /// A newer private frame owns the page; leave it untouched and let the fault retry.
    KeepPrivate,
    /// The mapping at the virtual page is no longer the one that faulted; reclassify.
    Stale,
    /// The live VMA no longer permits the access the original fault requested.
    PermissionDenied,
}

/// Fault access requested by the original exception.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultAccess {
    /// Load.
    Read,
    /// Store.
    Write,
    /// Instruction fetch.
    Execute,
}

/// The identity captured when a pager fault was prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaultToken {
    /// Address-space identity.
    pub space: u64,
    /// Mapping identity inside that address space.
    pub mapping: u64,
    /// Page index inside the mapped object.
    pub page: u64,
    /// Access the faulting instruction requested.
    pub access: FaultAccess,
}

/// The live mapping state sampled when a completion tries to install a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MappingView {
    /// Address-space identity now covering the address.
    pub space: u64,
    /// Mapping identity now covering the address.
    pub mapping: u64,
    /// Page index the live mapping would use for the address.
    pub page: u64,
    /// The live VMA still allows read.
    pub readable: bool,
    /// The live VMA still allows write.
    pub writable: bool,
    /// The live VMA still allows execute.
    pub executable: bool,
}

/// Decide the PTE action for a completed PageIn against the original fault token.
///
/// A completion whose space, mapping or page no longer matches is stale and must not edit the
/// current view. If the live VMA no longer permits the access the original fault requested,
/// the completion is a permission failure; it must not install a leaf with wider rights.
pub fn token_action(
    token: FaultToken,
    view: MappingView,
    shared: bool,
    previous_frame: Option<u64>,
    source_frame: u64,
) -> CompletionAction {
    if token.space != view.space || token.mapping != view.mapping || token.page != view.page {
        return CompletionAction::Stale;
    }
    let permitted = match token.access {
        FaultAccess::Read => view.readable,
        FaultAccess::Write => view.writable,
        FaultAccess::Execute => view.executable,
    };
    if !permitted {
        return CompletionAction::PermissionDenied;
    }
    match previous_frame {
        Some(frame) if frame != source_frame && !shared => CompletionAction::KeepPrivate,
        _ => CompletionAction::Install,
    }
}

/// Decide the PTE action for a completed PageIn (VF-13).
///
/// The completion may only edit the mapping that issued the fault. A private mapping that has
/// since received a different frame keeps that frame: it is the newer COW copy, and replacing it
/// would discard a store that completed while the pager request was in flight.
pub fn completion_action(
    shared: bool,
    expected_object: u64,
    current_object: u64,
    expected_page: u64,
    current_page: u64,
    previous_frame: Option<u64>,
    source_frame: u64,
) -> CompletionAction {
    if expected_object != current_object || expected_page != current_page {
        return CompletionAction::Stale;
    }
    match previous_frame {
        Some(frame) if frame != source_frame && !shared => CompletionAction::KeepPrivate,
        _ => CompletionAction::Install,
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
