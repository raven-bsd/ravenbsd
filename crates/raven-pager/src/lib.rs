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
    /// Unique id of the most recent writeback operation.
    write_generation: u64,
    /// Dirty generation captured by the writeback identified by `write_generation`.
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
            write_generation: 0,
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
            generation: self.write_generation,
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

/// One pager-backed object's page table.
pub struct PagerObject {
    pages: Vec<PageRecord>,
}

impl PagerObject {
    /// Create an object with `pages` absent pages.
    pub fn new(pages: usize) -> Option<Self> {
        if pages == 0 {
            return None;
        }
        let mut states = Vec::new();
        states.try_reserve(pages).ok()?;
        states.resize_with(pages, PageRecord::absent);
        Some(Self { pages: states })
    }

    /// Create an eager object whose pages are all present (anonymous `MEMOBJ_CREATE`).
    pub fn present(pages: usize) -> Option<Self> {
        let mut object = Self::new(pages)?;
        for page in &mut object.pages {
            page.state = PageState::Present;
        }
        Some(object)
    }

    /// Number of pages.
    pub fn len(&self) -> usize {
        self.pages.len()
    }

    /// True when the object has no pages (never constructed by the kernel).
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// Resident page records held by this object (S927 constructor-footprint evidence).
    pub fn records(&self) -> usize {
        self.pages.len()
    }

    /// Heap bytes held by the resident page records (S927 constructor-footprint evidence).
    pub fn heap_bytes(&self) -> usize {
        self.pages.capacity() * core::mem::size_of::<PageRecord>()
    }

    /// State of `page`, or `None` for an out-of-range index.
    pub fn state(&self, page: usize) -> Option<PageState> {
        self.pages.get(page).map(|record| record.state)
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
        self.pages
            .get(page)
            .is_some_and(|record| record.write_failed)
    }

    /// Join the writeback that is in flight on `page`, returning the generation this waiter is
    /// bound to. A caller that finds no writeback in flight evaluates the page state itself.
    ///
    /// The slot for this generation's terminal result is reserved here, so the publisher never
    /// allocates while it holds the state lock.
    pub fn join_page_out(&mut self, page: usize) -> PageOutJoin {
        let Some(record) = self.pages.get_mut(page) else {
            return PageOutJoin::Idle;
        };
        if record.state != PageState::Writing {
            return PageOutJoin::Idle;
        }
        if record.write_results.try_reserve(1).is_err() {
            return PageOutJoin::NoMemory;
        }
        record.write_joiners = record.write_joiners.saturating_add(1);
        PageOutJoin::Joined(record.write_generation)
    }

    /// True while the writeback joined as `generation` is still in flight.
    pub fn page_out_pending(&self, page: usize, generation: u64) -> bool {
        self.pages.get(page).is_some_and(|record| {
            record.state == PageState::Writing && record.write_generation == generation
        })
    }

    /// Terminal result of the writeback `generation` a waiter joined: `Some(true)` when the
    /// pager failed it, `None` while it is still in flight.
    ///
    /// The result belongs to the joined operation, so a retry that started after the join (and
    /// even completed) cannot change what this waiter observes.
    pub fn observe_page_out(&mut self, page: usize, generation: u64) -> Option<bool> {
        let record = self.pages.get_mut(page)?;
        if record.state == PageState::Writing && record.write_generation == generation {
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
        let Some(record) = self.pages.get_mut(page) else {
            return;
        };
        if record.state == PageState::Writing && record.write_generation == generation {
            record.write_joiners = record.write_joiners.saturating_sub(1);
        } else {
            record.release_write(generation);
        }
    }

    /// Number of terminal writeback results retained for joined waiters.
    pub fn writeback_results(&self, page: usize) -> usize {
        self.pages
            .get(page)
            .map_or(0, |record| record.write_results.len())
    }

    /// Mark a fault's page. The first fault becomes the PageIn owner; later faults wait.
    pub fn begin_page_in(&mut self, page: usize) -> PageIn {
        let Some(record) = self.pages.get_mut(page) else {
            return PageIn::Failed;
        };
        match record.state {
            PageState::Present | PageState::Dirty | PageState::Writing => PageIn::Present,
            PageState::InFlight => PageIn::Wait,
            PageState::Failed => PageIn::Failed,
            PageState::Absent => {
                record.state = PageState::InFlight;
                PageIn::Send
            }
        }
    }

    /// Complete a supply. Only an absent/in-flight page can be supplied; a late supply after a
    /// failure is ignored so a failed fault cannot be revived by a racing pager.
    pub fn supply(&mut self, page: usize) -> bool {
        let Some(record) = self.pages.get_mut(page) else {
            return false;
        };
        if matches!(record.state, PageState::Absent | PageState::InFlight) {
            record.state = PageState::Present;
            true
        } else {
            false
        }
    }

    /// Fail a page; every waiter will observe `Failed` and report `EIO`.
    pub fn fail(&mut self, page: usize) -> bool {
        let Some(record) = self.pages.get_mut(page) else {
            return false;
        };
        if matches!(record.state, PageState::Absent | PageState::InFlight) {
            record.state = PageState::Failed;
            true
        } else {
            false
        }
    }

    /// Mark a page dirty. A store during a PageOut keeps the page dirty: the current writeback
    /// may have captured older bytes, and the completion must observe the newer generation.
    pub fn mark_dirty(&mut self, page: usize) -> bool {
        let Some(record) = self.pages.get_mut(page) else {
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
        let Some(record) = self.pages.get_mut(page) else {
            return false;
        };
        record.writable_aliases = record.writable_aliases.saturating_add(1);
        true
    }

    /// Drop one writable shared PTE (unmapped or made read-only by `protect`).
    pub fn writable_alias_unmapped(&mut self, page: usize) -> bool {
        let Some(record) = self.pages.get_mut(page) else {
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
        self.pages
            .get(page)
            .is_some_and(|record| record.writable_aliases > 0)
    }

    /// Confirm the cross-CPU invalidation of one revoked writable alias.
    pub fn revocation_confirmed(&mut self, page: usize) -> bool {
        self.writable_alias_unmapped(page)
    }

    /// Start writeback of a dirty page and return the generation this owner must present when
    /// it completes. Only one owner exists per page; every other caller waits.
    pub fn begin_page_out(&mut self, page: usize) -> PageOut {
        let Some(record) = self.pages.get_mut(page) else {
            return PageOut::Clean;
        };
        match record.state {
            PageState::Present | PageState::Absent | PageState::Failed => PageOut::Clean,
            PageState::Writing | PageState::InFlight => PageOut::Wait,
            PageState::Dirty => {
                record.state = PageState::Writing;
                record.write_generation = record.write_generation.wrapping_add(1);
                record.write_capture = record.dirty_generation;
                record.write_failed = false;
                PageOut::Send(record.write_generation)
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
        let Some(record) = self.pages.get_mut(page) else {
            return false;
        };
        if record.state != PageState::Writing || record.write_generation != generation {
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
        let Some(record) = self.pages.get_mut(page) else {
            return false;
        };
        if record.state != PageState::Writing || record.write_generation != generation {
            return false;
        }
        record.retain_write(true);
        record.write_failed = true;
        record.state = PageState::Dirty;
        true
    }

    /// Number of dirty pages.
    pub fn dirty_pages(&self) -> usize {
        self.pages
            .iter()
            .filter(|record| record.state == PageState::Dirty)
            .count()
    }

    /// Number of pages with a PageIn or PageOut request in flight.
    pub fn in_flight(&self) -> usize {
        self.pages
            .iter()
            .filter(|record| matches!(record.state, PageState::InFlight | PageState::Writing))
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

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
