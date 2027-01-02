// SPDX-License-Identifier: MIT
// Copyright (c) 2017 Jeremy Soller
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The page-table mapper: map, unmap, protect, translate and address-space creation.
//!
//! The walker is encoding-neutral: every raw-descriptor decision goes through [`Encoding`], so
//! the same code drives x86-64 PTEs and aarch64 descriptors. [`X86_64Encoding`] reproduces the
//! historical S06 behaviour bit for bit; the default type parameter keeps every pre-S14a caller
//! source-compatible.
//!
//! Huge-page splitting is not implemented. Mapping a 4 KiB page over a 2 MiB/1 GiB page (or the
//! reverse) returns [`MapError::HugePageConflict`]; callers must unmap the huge mapping first.
//!
//! # Page-table frame ownership
//!
//! Removing a parent entry is not permission to return the detached child frame to the physical
//! allocator: a hardware page-table walker may still depend on that storage and translation
//! invalidation may not have completed. [`Mapper::unmap`] and [`Mapper::unmap_range`] therefore
//! leave empty intermediate tables attached by default. Callers that prune use
//! [`Mapper::unmap_retiring`] or [`Mapper::unmap_range_retiring`] with a caller-owned
//! [`DetachedTables`] collection; the frames stay retained there until the caller confirms
//! architecture completion. This rule is only safe for tables owned by this mapper: a user
//! address-space mapper must only unmap user addresses, because its kernel-half root entries
//! are shared with the kernel root.
//!
//! A mapper operation never allocates retirement metadata. When [`DetachedTables`] is full, the
//! mapper leaves further empty tables attached instead of detaching an unrecorded frame.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::page::encoding::{Encoding, X86_64Encoding};
use crate::page::retire::DetachedTables;
use crate::page::{Entry, PageFlags, PageSize, PageTable};
use crate::{FrameAllocator, MapError, PhysAddr, PhysMemory, TlbFlusher, VirtAddr, page_align_up};

/// How an unlink operation treats an intermediate table that became empty.
enum PruneSink<'a> {
    /// Leave the empty table attached to its parent.
    Keep,
    /// Unlink the empty table into the bounded detached collection.
    Detach(&'a mut DetachedTables),
}

/// TLB publications issued by one mapper transaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Publications {
    /// Single-page invalidations.
    pub pages: u64,
    /// Range invalidations.
    pub ranges: u64,
}

/// Result of one fresh-map transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreshMap {
    /// Leaves installed.
    pub leaves: u64,
    /// TLB publications issued by this transaction.
    pub publications: Publications,
}

/// Fate of one caller-supplied frame after a fresh-map transaction.
///
/// A failed transaction reports every input slot so the caller can release only frames whose
/// leaves are proven absent and retain unresolved identities under a durable owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshFrameOutcome {
    /// The transaction succeeded and installed this frame's leaf.
    Installed,
    /// This transaction installed the leaf and rollback proved it removed.
    Cleared,
    /// This transaction installed the leaf and rollback could not prove it removed.
    Unresolved,
    /// The mapping failed before this caller frame was installed.
    NeverInstalled,
    /// The mapping failed because this slot already held a leaf; the caller frame was never
    /// installed and the pre-existing leaf was left untouched.
    PreExisting,
}

fn set_all_fresh_outcomes(
    outcomes: &mut Option<&mut [FreshFrameOutcome]>,
    outcome: FreshFrameOutcome,
) {
    if let Some(slice) = outcomes.as_mut() {
        for slot in (*slice).iter_mut() {
            *slot = outcome;
        }
    }
}

fn set_fresh_outcome(
    outcomes: &mut Option<&mut [FreshFrameOutcome]>,
    index: usize,
    outcome: FreshFrameOutcome,
) {
    if let Some(slice) = outcomes.as_mut()
        && let Some(slot) = (*slice).get_mut(index)
    {
        *slot = outcome;
    }
}

/// Result of one range-removal transaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnmapRange {
    /// Leaves removed.
    pub leaves: u64,
    /// TLB publications issued by this transaction.
    pub publications: Publications,
}

/// A newly created address-space root and its outstanding construction token.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "the root construction token must be published or unwound"]
pub struct NewAddressSpace<T> {
    /// The freshly zeroed root frame.
    pub root: PhysAddr,
    /// Exclusive construction ownership of `root`.
    pub token: T,
}

impl<T> NewAddressSpace<T> {
    /// Split into the root address and its construction token.
    pub fn into_parts(self) -> (PhysAddr, T) {
        (self.root, self.token)
    }
}

struct PendingTable<A: FrameAllocator> {
    parent_phys: PhysAddr,
    parent_level: u8,
    parent_index: usize,
    frame: PhysAddr,
    token: Option<A::Token>,
    admitted: bool,
}

/// Mapping-operation counters collected since boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MappingStats {
    /// Leaves installed through a fresh-map transaction.
    pub fresh_leaves: u64,
    /// Leaves installed through the single-leaf [`Mapper::map`] path.
    pub single_leaves: u64,
    /// Live leaves whose protection was changed.
    pub protected_leaves: u64,
    /// Live leaves removed by [`Mapper::unmap`].
    pub removed_leaves: u64,
    /// Single-page invalidations issued by the mapper.
    pub page_invalidations: u64,
    /// Range invalidations issued by fresh-map transactions.
    pub range_invalidations: u64,
}

static FRESH_LEAVES: AtomicU64 = AtomicU64::new(0);
static SINGLE_LEAVES: AtomicU64 = AtomicU64::new(0);
static PROTECTED_LEAVES: AtomicU64 = AtomicU64::new(0);
static REMOVED_LEAVES: AtomicU64 = AtomicU64::new(0);
static PAGE_INVALIDATIONS: AtomicU64 = AtomicU64::new(0);
static RANGE_INVALIDATIONS: AtomicU64 = AtomicU64::new(0);

/// Snapshot the mapping counters.
pub fn mapping_stats() -> MappingStats {
    MappingStats {
        fresh_leaves: FRESH_LEAVES.load(Ordering::Relaxed),
        single_leaves: SINGLE_LEAVES.load(Ordering::Relaxed),
        protected_leaves: PROTECTED_LEAVES.load(Ordering::Relaxed),
        removed_leaves: REMOVED_LEAVES.load(Ordering::Relaxed),
        page_invalidations: PAGE_INVALIDATIONS.load(Ordering::Relaxed),
        range_invalidations: RANGE_INVALIDATIONS.load(Ordering::Relaxed),
    }
}

fn count(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

fn count_add(counter: &AtomicU64, value: u64) {
    counter.fetch_add(value, Ordering::Relaxed);
}

/// A page-table mapper over a caller-provided root table.
pub struct Mapper<'a, A: FrameAllocator, M: PhysMemory, T: TlbFlusher, E: Encoding = X86_64Encoding>
{
    root: PhysAddr,
    identity: u64,
    allocator: &'a mut A,
    memory: &'a M,
    tlb: &'a mut T,
    encoding: core::marker::PhantomData<E>,
}

impl<'a, A: FrameAllocator, M: PhysMemory, T: TlbFlusher> Mapper<'a, A, M, T, X86_64Encoding> {
    /// Build a mapper for `root`.
    ///
    /// Fails with [`MapError::Misaligned`] when the root is not page aligned, and with
    /// [`MapError::NotCanonical`] when it is outside the encodable physical range.
    pub fn new(
        root: PhysAddr,
        allocator: &'a mut A,
        memory: &'a M,
        tlb: &'a mut T,
    ) -> Result<Self, MapError> {
        Self::with_encoding(root, allocator, memory, tlb)
    }

    /// Build a mapper bound to the address-space root incarnation identity.
    pub fn with_identity(
        root: PhysAddr,
        identity: u64,
        allocator: &'a mut A,
        memory: &'a M,
        tlb: &'a mut T,
    ) -> Result<Self, MapError> {
        Self::with_encoding_and_identity(root, identity, allocator, memory, tlb)
    }
}

impl<'a, A: FrameAllocator, M: PhysMemory, T: TlbFlusher, E: Encoding> Mapper<'a, A, M, T, E> {
    /// Build a mapper for `root` with an explicit descriptor encoding.
    ///
    /// Same failure conditions as [`Mapper::new`].
    pub fn with_encoding(
        root: PhysAddr,
        allocator: &'a mut A,
        memory: &'a M,
        tlb: &'a mut T,
    ) -> Result<Self, MapError> {
        Self::with_encoding_and_identity(root, 0, allocator, memory, tlb)
    }

    /// Build a mapper with an explicit root incarnation identity.
    pub fn with_encoding_and_identity(
        root: PhysAddr,
        identity: u64,
        allocator: &'a mut A,
        memory: &'a M,
        tlb: &'a mut T,
    ) -> Result<Self, MapError> {
        if !root.0.is_multiple_of(crate::PAGE_SIZE) {
            return Err(MapError::Misaligned);
        }
        if root.0 > E::PHYS_ADDR_MASK {
            return Err(MapError::NotCanonical);
        }
        Ok(Self {
            root,
            identity,
            allocator,
            memory,
            tlb,
            encoding: core::marker::PhantomData,
        })
    }

    /// The root frame.
    pub const fn root(&self) -> PhysAddr {
        self.root
    }

    /// The root incarnation identity bound to this mapper (zero for unbound host models).
    pub const fn identity(&self) -> u64 {
        self.identity
    }

    /// The frame allocator.
    pub fn allocator_mut(&mut self) -> &mut A {
        self.allocator
    }

    /// Flush the whole TLB.
    pub fn flush_all(&mut self) {
        self.tlb.flush_all();
    }

    /// Map one page.
    ///
    /// The translation is published with one invalidation sequence for this page. A fresh range
    /// should use [`Mapper::map_fresh_range`] or [`Mapper::map_fresh_pages`] instead, so a batch
    /// pays one range invalidation rather than one per leaf.
    pub fn map(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        flags: PageFlags,
        size: PageSize,
    ) -> Result<(), MapError> {
        self.map_published(virt, phys, flags, size, flags.is_user())
    }

    /// Install one leaf with user-traversable ancestor tables, independently of the leaf's own
    /// privilege. This publishes a supervisor-only `PROT_NONE` leaf directly, without an
    /// intermediate user-readable descriptor that another CPU could cache.
    pub fn map_with_user_tables(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        flags: PageFlags,
        size: PageSize,
    ) -> Result<(), MapError> {
        self.map_published(virt, phys, flags, size, true)
    }

    fn map_published(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        flags: PageFlags,
        size: PageSize,
        user_tables: bool,
    ) -> Result<(), MapError> {
        self.map_unflushed_inner(virt, phys, flags, size, user_tables)?;
        count(&SINGLE_LEAVES);
        count(&PAGE_INVALIDATIONS);
        self.tlb.flush(virt);
        Ok(())
    }

    /// Install one leaf without publishing it.
    ///
    /// The caller must publish the translation before it can be observed, or remove the installed
    /// leaves before returning.
    fn map_unflushed(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        flags: PageFlags,
        size: PageSize,
    ) -> Result<(), MapError> {
        self.map_unflushed_inner(virt, phys, flags, size, flags.is_user())
    }

    fn map_unflushed_inner(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        flags: PageFlags,
        size: PageSize,
        user_tables: bool,
    ) -> Result<(), MapError> {
        if flags.is_write_execute() {
            return Err(MapError::WriteExecute);
        }
        if user_tables && !E::is_user_half(virt.data()) {
            return Err(MapError::UserKernelSplit);
        }
        if size == PageSize::Size1G {
            return Err(MapError::HugePageConflict);
        }
        if phys.0 > E::PHYS_ADDR_MASK || !E::is_canonical(virt.data()) {
            return Err(MapError::NotCanonical);
        }
        let align = size.bytes();
        if !virt.data().is_multiple_of(align) || !phys.0.is_multiple_of(align) {
            return Err(MapError::Misaligned);
        }

        let target_level = size.level();
        // New intermediate tables are allocated under exclusive construction tokens but not
        // linked until the leaf is in place. Any error before publication consumes those tokens
        // through `free_unlinked`.
        let mut new_tables: [Option<PendingTable<A>>; 3] = [None, None, None];
        let mut table = PageTable::new(self.root, (E::PAGE_LEVELS - 1) as u8);
        loop {
            let index = table.index_of(virt);
            let entry = match table.entry_acquire(self.memory, index) {
                Some(entry) => entry,
                None => {
                    self.free_unlinked(&mut new_tables);
                    return Err(MapError::OutOfFrames);
                }
            };

            if table.level() == target_level {
                if E::is_present(entry.raw()) {
                    self.free_unlinked(&mut new_tables);
                    if target_level > 0 && E::is_table(entry.raw(), target_level) {
                        return Err(MapError::HugePageConflict);
                    }
                    return Err(MapError::AlreadyMapped);
                }
                let new_entry = Entry::from_raw(E::leaf(phys, flags, size));
                if !table.set_entry(self.memory, index, new_entry) {
                    self.free_unlinked(&mut new_tables);
                    return Err(MapError::OutOfFrames);
                }
                break;
            }

            if E::is_present(entry.raw()) && !E::is_table(entry.raw(), table.level()) {
                self.free_unlinked(&mut new_tables);
                return Err(MapError::HugePageConflict);
            }

            table = if E::is_present(entry.raw()) {
                let child = entry.address();
                if !child.0.is_multiple_of(crate::PAGE_SIZE) {
                    self.free_unlinked(&mut new_tables);
                    return Err(MapError::HugePageConflict);
                }
                PageTable::new(child, table.level() - 1)
            } else {
                let (frame, token) = match self.allocator.allocate_table() {
                    Some(allocation) => allocation,
                    None => {
                        self.free_unlinked(&mut new_tables);
                        return Err(MapError::OutOfFrames);
                    }
                };
                if !frame.0.is_multiple_of(crate::PAGE_SIZE) || frame.0 > E::PHYS_ADDR_MASK {
                    self.allocator.free_unlinked(frame, token);
                    self.free_unlinked(&mut new_tables);
                    return Err(MapError::NotCanonical);
                }
                if let Err(error) = self.zero_frame(frame) {
                    self.allocator.free_unlinked(frame, token);
                    self.free_unlinked(&mut new_tables);
                    return Err(error);
                }
                let parent = table;
                let Some(slot) = new_tables.iter_mut().find(|slot| slot.is_none()) else {
                    self.allocator.free_unlinked(frame, token);
                    self.free_unlinked(&mut new_tables);
                    return Err(MapError::OutOfFrames);
                };
                *slot = Some(PendingTable {
                    parent_phys: parent.phys(),
                    parent_level: parent.level(),
                    parent_index: index,
                    frame,
                    token: Some(token),
                    admitted: false,
                });
                PageTable::new(frame, table.level() - 1)
            };
        }

        // Preflight every directed table before any new table is linked. With a conforming
        // PhysMemory the link stores below cannot fail; if one still does, the frames that were
        // linked must not be freed without architecture completion. Keeping them retained is the
        // safe failure disposition, while allocation failures above have already returned only
        // never-linked frames through their tokens.
        for entry in new_tables.iter().flatten() {
            if entry.parent_index >= crate::PAGE_ENTRIES
                || self.memory.phys_to_virt(entry.parent_phys).is_null()
            {
                self.free_unlinked(&mut new_tables);
                return Err(MapError::OutOfFrames);
            }
        }

        // Admit every new frame before any parent link can publish a reachable pointer. Admission
        // consumes each construction token and returns a rollback-capable admission token. If any
        // admission fails, roll back only the already-admitted prefix using those tokens, then
        // unwind every still-construction frame.
        for index in 0..new_tables.len() {
            let Some(mut entry) = new_tables[index].take() else {
                continue;
            };
            let frame = entry.frame;
            let token = entry.token.take().unwrap_or_default();
            match self.allocator.table_linked(frame, token) {
                Ok(admitted) => {
                    entry.token = Some(admitted);
                    entry.admitted = true;
                    new_tables[index] = Some(entry);
                }
                Err((_, token)) => {
                    entry.token = Some(token);
                    entry.admitted = false;
                    new_tables[index] = Some(entry);
                    for previous in new_tables.iter_mut() {
                        let Some(mut previous_entry) = previous.take() else {
                            continue;
                        };
                        if previous_entry.admitted {
                            let previous_frame = previous_entry.frame;
                            let previous_token = previous_entry.token.take().unwrap_or_default();
                            match self
                                .allocator
                                .table_unlinked(previous_frame, previous_token)
                            {
                                Ok(token) => previous_entry.token = Some(token),
                                Err((frame, _token)) => {
                                    // Rollback was refused. The frame can no longer return to
                                    // construction ownership, so preserve its exact identity
                                    // before unwinding the remaining construction frames.
                                    previous_entry.token = None;
                                    self.allocator.quarantine_table(frame);
                                }
                            }
                            previous_entry.admitted = false;
                        }
                        *previous = Some(previous_entry);
                    }
                    self.free_unlinked(&mut new_tables);
                    return Err(MapError::OutOfFrames);
                }
            }
        }

        // Consume every admission right before the first parent link can publish a table. After
        // this point no token exists that can return a published frame to construction ownership.
        let mut published_all = true;
        for entry in new_tables.iter_mut().flatten() {
            let frame = entry.frame;
            let Some(token) = entry.token.take() else {
                published_all = false;
                break;
            };
            if !self.allocator.table_published(frame, token) {
                published_all = false;
                break;
            }
            entry.admitted = false;
        }
        if !published_all {
            self.quarantine_tables(&mut new_tables);
            return Err(MapError::OutOfFrames);
        }

        let user = user_tables;
        // Link top-down after the leaf write. Every child frame was zeroed and the leaf
        // descriptor was installed before this loop. Each parent link is published with release
        // ordering; a concurrent walker loads every parent link with acquire ordering before it
        // dereferences the child, so the child initialization (including untouched sibling
        // slots) happens-before the reader's descriptor reads. Nothing above the leaf can fail
        // on a valid direct map; if a broken PhysMemory still fails, unlink only links whose
        // clear write succeeds and keep any unverified chain reachable under the single live root
        // owner instead of recording the same frame as both attached and quarantined.
        for (linked, entry) in new_tables.iter().flatten().enumerate() {
            let parent = PageTable::new(entry.parent_phys, entry.parent_level);
            if !parent.set_entry_release(
                self.memory,
                entry.parent_index,
                Entry::from_raw(E::table(entry.frame, user)),
            ) {
                let mut cleared_prefix = [false; 3];
                for index in (0..linked).rev() {
                    let Some(previous) = new_tables[index].as_ref() else {
                        continue;
                    };
                    let cleared = PageTable::new(previous.parent_phys, previous.parent_level)
                        .set_entry(self.memory, previous.parent_index, Entry::from_raw(0));
                    if cleared {
                        cleared_prefix[index] = true;
                    } else {
                        // A failed clear keeps this frame and every ancestor link reachable from
                        // the live root; leave the prefix attached under that single owner.
                        break;
                    }
                }
                for index in 0..new_tables.len() {
                    let Some(mut entry) = new_tables[index].take() else {
                        continue;
                    };
                    entry.token.take();
                    let unlinked = index >= linked || cleared_prefix[index];
                    if unlinked {
                        self.allocator.quarantine_table(entry.frame);
                    }
                }
                return Err(MapError::OutOfFrames);
            }
        }
        Ok(())
    }

    /// Unmap the page at `virt` and return its physical base.
    ///
    /// Empty intermediate tables stay attached to their parent. This is the safe default for a
    /// caller that has no completion context: no page-table frame is returned to the allocator
    /// before translation invalidation and hardware page-table walk completion. Use
    /// [`Mapper::unmap_retiring`] when empty tables should be pruned into a retained collection.
    pub fn unmap(&mut self, virt: VirtAddr) -> Result<PhysAddr, MapError> {
        let phys = self.unmap_unflushed(virt, &mut PruneSink::Keep)?;
        count(&REMOVED_LEAVES);
        count(&PAGE_INVALIDATIONS);
        self.tlb.flush(virt);
        Ok(phys)
    }

    /// Unmap the page at `virt`, detaching empty intermediate tables into `detached`.
    ///
    /// The detached frames remain allocated and owned by `detached`; the caller must retain
    /// them until every applicable TLB invalidation and hardware page-table walk completion has
    /// succeeded, then release them. If `detached` is full, further empty tables stay attached.
    pub fn unmap_retiring(
        &mut self,
        virt: VirtAddr,
        detached: &mut DetachedTables,
    ) -> Result<PhysAddr, MapError> {
        if self.identity == 0
            || !detached.accepts_removal(self.root, self.identity, virt.data(), crate::PAGE_SIZE)
        {
            return Err(MapError::RemovalBinding);
        }
        let result = {
            let mut sink = PruneSink::Detach(detached);
            self.unmap_unflushed(virt, &mut sink)
        };
        match result {
            Ok(phys) => {
                count(&REMOVED_LEAVES);
                count(&PAGE_INVALIDATIONS);
                self.tlb.flush(virt);
                Ok(phys)
            }
            Err(error) => {
                if detached.removed_range().is_some() {
                    detached.mark_failed();
                }
                Err(error)
            }
        }
    }

    /// Remove one leaf and optionally prune empty tables without publishing the removal.
    fn unmap_unflushed(
        &mut self,
        virt: VirtAddr,
        sink: &mut PruneSink<'_>,
    ) -> Result<PhysAddr, MapError> {
        let (table, index, entry, size) = self.locate_checked(virt)?;
        if !E::is_present(entry.raw()) {
            return Err(MapError::NotMapped);
        }
        if matches!(sink, PruneSink::Detach(_)) && size != PageSize::Size4K {
            return Err(MapError::HugePageConflict);
        }
        let phys = entry.address();
        if !table.set_entry(self.memory, index, Entry::from_raw(0)) {
            return Err(MapError::NotMapped);
        }
        if let PruneSink::Detach(detached) = sink
            && !detached.record_removed(virt.data(), crate::PAGE_SIZE)
        {
            let _ = table.set_entry_release(self.memory, index, entry);
            return Err(MapError::RemovalBinding);
        }
        self.prune_unflushed(
            PageTable::new(self.root, (E::PAGE_LEVELS - 1) as u8),
            virt,
            sink,
        );
        Ok(phys)
    }

    /// Remove `len` bytes of 4 KiB leaves and publish the removal once.
    ///
    /// `virt` must be page aligned and every page in the range must be mapped. The leaves are
    /// removed first and the removed prefix is published with one [`TlbFlusher::flush_range`]
    /// call, matching DragonFly `pmap_inval_bulk_flush` accumulating a range before one targeted
    /// invalidation. A missing leaf still publishes the prefix removed before the error, so a
    /// caller that keeps the frames never leaves a stale translation behind. Empty intermediate
    /// tables stay attached, as with [`Mapper::unmap`]; use [`Mapper::unmap_range_retiring`] to
    /// detach them into a retained collection.
    /// Returns the number of leaves removed.
    pub fn unmap_range(&mut self, virt: VirtAddr, len: u64) -> Result<UnmapRange, MapError> {
        let mut sink = PruneSink::Keep;
        self.unmap_range_with_sink(virt, len, &mut sink)
    }

    /// Remove a range and detach emptied intermediate tables into `detached`.
    ///
    /// Partial failure still publishes the removed prefix and leaves every table detached from
    /// that prefix in `detached`; the caller owns those frames even when this returns an error.
    pub fn unmap_range_retiring(
        &mut self,
        virt: VirtAddr,
        len: u64,
        detached: &mut DetachedTables,
    ) -> Result<UnmapRange, MapError> {
        if len == 0 {
            return Ok(UnmapRange::default());
        }
        if !virt.data().is_multiple_of(crate::PAGE_SIZE) {
            return Err(MapError::Misaligned);
        }
        let len = page_align_up(len).ok_or(MapError::NotCanonical)?;
        if self.identity == 0
            || !detached.accepts_removal(self.root, self.identity, virt.data(), len)
        {
            return Err(MapError::RemovalBinding);
        }
        let result = {
            let mut sink = PruneSink::Detach(detached);
            self.unmap_range_with_sink(virt, len, &mut sink)
        };
        if result.is_err() && detached.removed_range().is_some() {
            detached.mark_failed();
        }
        result
    }

    fn unmap_range_with_sink(
        &mut self,
        virt: VirtAddr,
        len: u64,
        sink: &mut PruneSink<'_>,
    ) -> Result<UnmapRange, MapError> {
        if len == 0 {
            return Ok(UnmapRange::default());
        }
        if !virt.data().is_multiple_of(crate::PAGE_SIZE) {
            return Err(MapError::Misaligned);
        }
        let len = page_align_up(len).ok_or(MapError::NotCanonical)?;
        let end = virt.data().checked_add(len).ok_or(MapError::NotCanonical)?;
        if !E::is_canonical(virt.data()) || !E::is_canonical(end - 1) {
            return Err(MapError::NotCanonical);
        }

        let mut removed = 0u64;
        let mut result = Ok(());
        let mut address = virt.data();
        while address < end {
            let Some(page) = VirtAddr::new_raw(address) else {
                result = Err(MapError::NotCanonical);
                break;
            };
            if let Err(error) = self.unmap_unflushed(page, sink) {
                result = Err(error);
                break;
            }
            removed = removed.saturating_add(crate::PAGE_SIZE);
            address = address.saturating_add(crate::PAGE_SIZE);
        }
        if removed > 0 {
            count_add(&REMOVED_LEAVES, removed / crate::PAGE_SIZE);
            count(&RANGE_INVALIDATIONS);
            self.tlb.flush_range(virt, removed);
        }
        result.map(|()| UnmapRange {
            leaves: removed / crate::PAGE_SIZE,
            publications: Publications {
                pages: 0,
                ranges: 1,
            },
        })
    }

    /// Translate `virt`, distinguishing a readable absent entry from an unreadable table path.
    ///
    /// `Ok(None)` means every traversed table entry was readable and no leaf is present;
    /// `Err(MapError::UnreadableTable)` means the mapping state could not be established and
    /// callers performing retirement or revocation must fail closed.
    pub fn translate_checked(
        &mut self,
        virt: VirtAddr,
    ) -> Result<Option<(PhysAddr, PageFlags, PageSize)>, MapError> {
        let (_table, _index, entry, size) = self.locate_checked(virt)?;
        if !E::is_present(entry.raw()) {
            return Ok(None);
        }
        let level = size.level();
        let (phys, flags, size) = E::decode(entry.raw(), level);
        Ok(Some((phys, flags, size)))
    }

    /// Translate `virt` to its physical page base, flags and page size.
    ///
    /// Compatibility wrapper that collapses unreadable and absent to `None`; retirement and
    /// revocation paths use [`Self::translate_checked`].
    pub fn translate(&mut self, virt: VirtAddr) -> Option<(PhysAddr, PageFlags, PageSize)> {
        self.translate_checked(virt).ok().flatten()
    }

    /// Count the mapped base pages in a page-aligned virtual range.
    ///
    /// Skip absent subtrees and count only the part of a huge leaf inside the range.
    /// Invalid ranges count as zero.
    pub fn count_mapped_pages(&self, start: VirtAddr, len: u64) -> u64 {
        let start = start.data();
        let Some(end) = start.checked_add(len) else {
            return 0;
        };
        if len == 0
            || !start.is_multiple_of(crate::PAGE_SIZE)
            || !len.is_multiple_of(crate::PAGE_SIZE)
            || !E::is_canonical(start)
            || !E::is_canonical(end - 1)
            || E::is_user_half(start) != E::is_user_half(end - 1)
        {
            return 0;
        }
        let root = PageTable::new(self.root, (E::PAGE_LEVELS - 1) as u8);
        self.count_in_table(root, start, end)
    }

    fn count_in_table(&self, table: PageTable, mut start: u64, end: u64) -> u64 {
        let level = table.level();
        if level == 0 {
            // The parent clipped this subrange to a single leaf table.
            let first = (start / crate::PAGE_SIZE) as usize & (crate::PAGE_ENTRIES - 1);
            let pages = ((end - start) / crate::PAGE_SIZE) as usize;
            return table
                .entries(self.memory, first, pages)
                .map_or(0, |entries| {
                    entries.filter(|entry| E::is_present(entry.raw())).count() as u64
                });
        }
        let span = crate::PAGE_SIZE << (level as usize * crate::PAGE_ENTRY_SHIFT);
        let mut count = 0;
        while start < end {
            let index = (start / span) as usize & (crate::PAGE_ENTRIES - 1);
            let next = start.saturating_add(span - start % span).min(end);
            if let Some(entry) = table.entry_acquire(self.memory, index)
                && E::is_present(entry.raw())
            {
                if E::is_table(entry.raw(), level) {
                    let child = PageTable::new(entry.address(), level - 1);
                    count += self.count_in_table(child, start, next);
                } else {
                    count += (next - start) / crate::PAGE_SIZE;
                }
            }
            start = next;
        }
        count
    }

    /// Change the flags of the mapped page at `virt`.
    pub fn protect(&mut self, virt: VirtAddr, flags: PageFlags) -> Result<(), MapError> {
        if flags.is_write_execute() {
            return Err(MapError::WriteExecute);
        }
        if flags.is_user() && !E::is_user_half(virt.data()) {
            return Err(MapError::UserKernelSplit);
        }
        let (table, index, entry, size) = self.locate_checked(virt)?;
        if !E::is_present(entry.raw()) {
            return Err(MapError::NotMapped);
        }
        // Rebuild the descriptor from the address and the level's granularity so the shape
        // (huge/block vs page) and the present bits survive the flag change.
        let updated = Entry::from_raw(E::leaf(entry.address(), flags, size));
        if !table.set_entry(self.memory, index, updated) {
            return Err(MapError::NotMapped);
        }
        count(&PROTECTED_LEAVES);
        count(&PAGE_INVALIDATIONS);
        self.tlb.flush(virt);
        Ok(())
    }

    /// Map `len` bytes, preferring 2 MiB pages where both addresses and the length allow it.
    ///
    /// On error, mappings created earlier in the range are not rolled back.
    pub fn map_range(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        len: u64,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        if flags.is_write_execute() {
            return Err(MapError::WriteExecute);
        }
        if len == 0 {
            return Ok(());
        }
        let len = page_align_up(len).ok_or(MapError::NotCanonical)?;
        let end = virt.data().checked_add(len).ok_or(MapError::NotCanonical)?;
        if !E::is_canonical(virt.data()) || !E::is_canonical(end - 1) {
            return Err(MapError::NotCanonical);
        }
        let phys_end = phys.0.checked_add(len).ok_or(MapError::NotCanonical)?;
        if phys_end > E::PHYS_ADDR_MASK.saturating_add(1) {
            return Err(MapError::NotCanonical);
        }

        let mut current_virt = virt.data();
        let mut current_phys = phys.0;
        let mut remaining = len;
        while remaining > 0 {
            let size = if remaining >= PageSize::Size2M.bytes()
                && current_virt.is_multiple_of(PageSize::Size2M.bytes())
                && current_phys.is_multiple_of(PageSize::Size2M.bytes())
            {
                PageSize::Size2M
            } else {
                PageSize::Size4K
            };
            let step = size.bytes().min(remaining);
            if step < size.bytes() {
                return Err(MapError::Misaligned);
            }
            let page = VirtAddr::new_raw(current_virt).ok_or(MapError::NotCanonical)?;
            self.map(page, PhysAddr(current_phys), flags, size)?;
            current_virt = current_virt
                .checked_add(step)
                .ok_or(MapError::NotCanonical)?;
            current_phys = current_phys
                .checked_add(step)
                .ok_or(MapError::NotCanonical)?;
            remaining -= step;
        }
        Ok(())
    }

    /// Map `len` bytes of fresh, previously unmapped leaves and publish them once.
    ///
    /// Prefers 2 MiB leaves exactly as [`Mapper::map_range`] does. The batch is for a range that
    /// is known to be unmapped: a live mapping at any leaf fails with [`MapError::AlreadyMapped`],
    /// and every leaf installed so far is removed again before the error is returned. The leaf
    /// writes are published with one [`TlbFlusher::flush_range`] call, matching FreeBSD
    /// `pmap_enter` (store the fresh entry, then one `dsb(ishst)`) rather than one invalidation
    /// sequence per leaf. Returns the number of leaves installed.
    pub fn map_fresh_range(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        len: u64,
        flags: PageFlags,
    ) -> Result<u64, MapError> {
        if flags.is_write_execute() {
            return Err(MapError::WriteExecute);
        }
        if len == 0 {
            return Ok(0);
        }
        let len = page_align_up(len).ok_or(MapError::NotCanonical)?;
        let end = virt.data().checked_add(len).ok_or(MapError::NotCanonical)?;
        if !E::is_canonical(virt.data()) || !E::is_canonical(end - 1) {
            return Err(MapError::NotCanonical);
        }
        let phys_end = phys.0.checked_add(len).ok_or(MapError::NotCanonical)?;
        if phys_end > E::PHYS_ADDR_MASK.saturating_add(1) {
            return Err(MapError::NotCanonical);
        }

        let mut current_virt = virt.data();
        let mut current_phys = phys.0;
        let mut remaining = len;
        let mut installed = 0u64;
        let mut leaves = 0u64;
        while remaining > 0 {
            let size = if remaining >= PageSize::Size2M.bytes()
                && current_virt.is_multiple_of(PageSize::Size2M.bytes())
                && current_phys.is_multiple_of(PageSize::Size2M.bytes())
            {
                PageSize::Size2M
            } else {
                PageSize::Size4K
            };
            let step = size.bytes().min(remaining);
            if step < size.bytes() {
                let error = self.fresh_failure(virt, installed, MapError::Misaligned);
                return Err(error);
            }
            let Some(page) = VirtAddr::new_raw(current_virt) else {
                let error = self.fresh_failure(virt, installed, MapError::NotCanonical);
                return Err(error);
            };
            if let Err(error) = self.map_unflushed(page, PhysAddr(current_phys), flags, size) {
                let error = self.fresh_failure(virt, installed, error);
                return Err(error);
            }
            installed = installed.saturating_add(step);
            leaves = leaves.saturating_add(1);
            let Some(next_virt) = current_virt.checked_add(step) else {
                let error = self.fresh_failure(virt, installed, MapError::NotCanonical);
                return Err(error);
            };
            let Some(next_phys) = current_phys.checked_add(step) else {
                let error = self.fresh_failure(virt, installed, MapError::NotCanonical);
                return Err(error);
            };
            current_virt = next_virt;
            current_phys = next_phys;
            remaining -= step;
        }
        count_add(&FRESH_LEAVES, leaves);
        count(&RANGE_INVALIDATIONS);
        self.tlb.flush_range(virt, installed);
        Ok(leaves)
    }

    /// Map a list of non-contiguous 4 KiB frames at consecutive virtual pages and publish once.
    ///
    /// This is the heap form of [`Mapper::map_fresh_range`]: the frame allocator hands out
    /// arbitrary frames, so the physical addresses cannot be expressed as one linear range.
    /// Every page must be unmapped before the call; on any failure the leaves installed by this
    /// call are removed and the error is returned. Returns the number of leaves installed.
    pub fn map_fresh_pages(
        &mut self,
        virt: VirtAddr,
        frames: &[PhysAddr],
        flags: PageFlags,
    ) -> Result<u64, MapError> {
        self.map_fresh_pages_counted(virt, frames, flags)
            .map(|mapped| mapped.leaves)
    }

    /// Map fresh non-contiguous pages and report every input frame's disposition.
    ///
    /// On failure the caller can distinguish cleared, still-unresolved, never-installed and
    /// pre-existing slots. The transaction remains allocation-free in the mapper.
    pub fn map_fresh_pages_recorded(
        &mut self,
        virt: VirtAddr,
        frames: &[PhysAddr],
        flags: PageFlags,
        outcomes: &mut [FreshFrameOutcome],
    ) -> Result<u64, MapError> {
        self.map_fresh_pages_counted_recorded(virt, frames, flags, outcomes)
            .map(|mapped| mapped.leaves)
    }

    /// Map a list of non-contiguous 4 KiB frames and report the TLB publications it issued.
    ///
    /// This is the observable form of [`Mapper::map_fresh_pages`]: a caller that measures a
    /// single transaction gets its own leaf and publication counts, not a process-wide delta
    /// that other CPUs can change at the same time.
    pub fn map_fresh_pages_counted(
        &mut self,
        virt: VirtAddr,
        frames: &[PhysAddr],
        flags: PageFlags,
    ) -> Result<FreshMap, MapError> {
        self.map_fresh_pages_inner(virt, frames, flags, None)
    }

    /// Observable fresh-map form that also fills exact per-frame rollback outcomes.
    pub fn map_fresh_pages_counted_recorded(
        &mut self,
        virt: VirtAddr,
        frames: &[PhysAddr],
        flags: PageFlags,
        outcomes: &mut [FreshFrameOutcome],
    ) -> Result<FreshMap, MapError> {
        self.map_fresh_pages_inner(virt, frames, flags, Some(outcomes))
    }

    fn map_fresh_pages_inner(
        &mut self,
        virt: VirtAddr,
        frames: &[PhysAddr],
        flags: PageFlags,
        mut outcomes: Option<&mut [FreshFrameOutcome]>,
    ) -> Result<FreshMap, MapError> {
        set_all_fresh_outcomes(&mut outcomes, FreshFrameOutcome::NeverInstalled);
        if flags.is_write_execute() {
            return Err(MapError::WriteExecute);
        }
        if frames.is_empty() {
            return Ok(FreshMap {
                leaves: 0,
                publications: Publications::default(),
            });
        }
        if flags.is_user() && !E::is_user_half(virt.data()) {
            return Err(MapError::UserKernelSplit);
        }
        let len = (frames.len() as u64)
            .checked_mul(crate::PAGE_SIZE)
            .ok_or(MapError::NotCanonical)?;
        let end = virt.data().checked_add(len).ok_or(MapError::NotCanonical)?;
        if !E::is_canonical(virt.data()) || !E::is_canonical(end - 1) {
            return Err(MapError::NotCanonical);
        }
        if !virt.data().is_multiple_of(crate::PAGE_SIZE) {
            return Err(MapError::Misaligned);
        }
        for frame in frames {
            if frame.0 > E::PHYS_ADDR_MASK || !frame.0.is_multiple_of(crate::PAGE_SIZE) {
                return Err(MapError::NotCanonical);
            }
        }

        let mut installed = 0u64;
        let mut failure = None;
        for (index, frame) in frames.iter().enumerate() {
            let Some(address) = virt.data().checked_add(installed) else {
                failure = Some((index, MapError::NotCanonical, false));
                break;
            };
            let Some(page) = VirtAddr::new_raw(address) else {
                failure = Some((index, MapError::NotCanonical, false));
                break;
            };
            if let Err(error) = self.map_unflushed(page, *frame, flags, PageSize::Size4K) {
                failure = Some((index, error, error == MapError::AlreadyMapped));
                break;
            }
            installed = installed.saturating_add(crate::PAGE_SIZE);
        }
        if let Some((failed_index, error, preexisting)) = failure {
            let installed_pages = usize::try_from(installed / crate::PAGE_SIZE).unwrap_or(0);
            let mut any_unresolved = false;
            for index in 0..installed_pages {
                let address = virt
                    .data()
                    .saturating_add((index as u64).saturating_mul(crate::PAGE_SIZE));
                let outcome = match VirtAddr::new_raw(address) {
                    Some(page) => {
                        let mut sink = PruneSink::Keep;
                        match self.unmap_unflushed(page, &mut sink) {
                            Ok(_) => FreshFrameOutcome::Cleared,
                            Err(_) => match self.translate_checked(page) {
                                Ok(None) => FreshFrameOutcome::Cleared,
                                Ok(Some(_)) | Err(_) => {
                                    any_unresolved = true;
                                    FreshFrameOutcome::Unresolved
                                }
                            },
                        }
                    }
                    None => {
                        any_unresolved = true;
                        FreshFrameOutcome::Unresolved
                    }
                };
                set_fresh_outcome(&mut outcomes, index, outcome);
            }
            set_fresh_outcome(
                &mut outcomes,
                failed_index,
                if preexisting {
                    FreshFrameOutcome::PreExisting
                } else {
                    FreshFrameOutcome::NeverInstalled
                },
            );
            if installed > 0 {
                count(&RANGE_INVALIDATIONS);
                self.tlb.flush_range(virt, installed);
            }
            return Err(if any_unresolved {
                MapError::RollbackIncomplete
            } else {
                error
            });
        }
        let leaves = frames.len() as u64;
        set_all_fresh_outcomes(&mut outcomes, FreshFrameOutcome::Installed);
        count_add(&FRESH_LEAVES, leaves);
        count(&RANGE_INVALIDATIONS);
        self.tlb.flush_range(virt, installed);
        Ok(FreshMap {
            leaves,
            publications: Publications {
                pages: 0,
                ranges: 1,
            },
        })
    }

    /// Remove the leaves installed by a fresh transaction and publish the rollback.
    ///
    /// Every installed leaf must be proven removed. Any read or clear failure returns
    /// `RollbackIncomplete` after publishing the attempted rollback range so the caller retains
    /// the affected payload and metadata instead of freeing a still-mapped frame.
    fn rollback_fresh(&mut self, start: VirtAddr, len: u64) -> Result<(), MapError> {
        if len == 0 {
            return Ok(());
        }
        let end = start.data().saturating_add(len);
        let mut address = start.data();
        let mut sink = PruneSink::Keep;
        let mut complete = true;
        while address < end {
            let Some(virt) = VirtAddr::new_raw(address) else {
                complete = false;
                break;
            };
            if self.unmap_unflushed(virt, &mut sink).is_err() {
                complete = false;
                break;
            }
            address = address.saturating_add(crate::PAGE_SIZE);
        }
        count(&RANGE_INVALIDATIONS);
        self.tlb.flush_range(start, len);
        if complete {
            Ok(())
        } else {
            Err(MapError::RollbackIncomplete)
        }
    }

    /// Roll back a failed fresh transaction, preserving any original error only when rollback
    /// proved every installed leaf removed.
    fn fresh_failure(&mut self, start: VirtAddr, installed: u64, error: MapError) -> MapError {
        match self.rollback_fresh(start, installed) {
            Ok(()) => error,
            Err(_) => MapError::RollbackIncomplete,
        }
    }

    /// Create a new address space whose upper root half is copied from `copy_kernel_half_from`.
    ///
    /// The upper half is entries 256..512: bit 47 of the virtual address selects TTBR0 vs TTBR1
    /// on aarch64 and the user vs kernel half on x86-64, so the same split applies to both.
    /// The returned root remains construction-owned until its token is published or unwound.
    pub fn new_address_space(
        &mut self,
        copy_kernel_half_from: PhysAddr,
    ) -> Result<NewAddressSpace<A::Token>, MapError> {
        if !copy_kernel_half_from.0.is_multiple_of(crate::PAGE_SIZE)
            || copy_kernel_half_from.0 > E::PHYS_ADDR_MASK
        {
            return Err(MapError::Misaligned);
        }
        let (root, token) = self
            .allocator
            .allocate_table()
            .ok_or(MapError::OutOfFrames)?;
        if !root.0.is_multiple_of(crate::PAGE_SIZE) || root.0 > E::PHYS_ADDR_MASK {
            self.allocator.free_unlinked(root, token);
            return Err(MapError::NotCanonical);
        }
        if let Err(error) = self.zero_frame(root) {
            self.allocator.free_unlinked(root, token);
            return Err(error);
        }
        let source = match self.frame_pointer(copy_kernel_half_from) {
            Ok(pointer) => pointer,
            Err(error) => {
                self.allocator.free_unlinked(root, token);
                return Err(error);
            }
        };
        let destination = match self.frame_pointer(root) {
            Ok(pointer) => pointer,
            Err(error) => {
                self.allocator.free_unlinked(root, token);
                return Err(error);
            }
        };
        for index in crate::PAGE_ENTRIES / 2..crate::PAGE_ENTRIES {
            // SAFETY: both pointers refer to 4 KiB page-table frames returned by the direct map;
            // `index` is in bounds and entries are 8-byte aligned atomic words.
            let value = unsafe { (*source.add(index)).load(Ordering::Relaxed) };
            // SAFETY: same invariant for the freshly zeroed destination frame.
            unsafe {
                (*destination.add(index)).store(value, Ordering::Relaxed);
            }
        }
        Ok(NewAddressSpace { root, token })
    }

    fn locate_checked(
        &self,
        virt: VirtAddr,
    ) -> Result<(PageTable, usize, Entry, PageSize), MapError> {
        let mut table = PageTable::new(self.root, (E::PAGE_LEVELS - 1) as u8);
        loop {
            let index = table.index_of(virt);
            let Some(entry) = table.entry_acquire(self.memory, index) else {
                return Err(MapError::UnreadableTable);
            };
            if !E::is_present(entry.raw()) {
                return Ok((table, index, entry, page_size_for_level(table.level())));
            }
            if !E::is_table(entry.raw(), table.level()) {
                return Ok((table, index, entry, page_size_for_level(table.level())));
            }
            if table.level() == 0 {
                return Ok((table, index, entry, PageSize::Size4K));
            }
            table = PageTable::new(entry.address(), table.level() - 1);
        }
    }

    fn prune_unflushed(&mut self, table: PageTable, virt: VirtAddr, sink: &mut PruneSink<'_>) {
        if table.level() == 0 {
            return;
        }
        let index = table.index_of(virt);
        let Some(entry) = table.entry_acquire(self.memory, index) else {
            return;
        };
        if !E::is_present(entry.raw()) || !E::is_table(entry.raw(), table.level()) {
            return;
        }
        let child = PageTable::new(entry.address(), table.level() - 1);
        self.prune_unflushed(child, virt, sink);
        if !child.is_empty(self.memory) {
            return;
        }
        let PruneSink::Detach(detached) = sink else {
            // The safe default keeps every empty intermediate table attached.
            return;
        };
        if detached.is_full()
            || !detached.accepts_removal(self.root, self.identity, virt.data(), crate::PAGE_SIZE)
        {
            // Bounded refusal: the empty table stays attached, so its frame remains owned by the
            // address space and can be reclaimed by later destruction.
            return;
        }
        if !table.set_entry(self.memory, index, Entry::from_raw(0)) {
            return;
        }
        let Some(token) = self.allocator.table_detached(child.phys()) else {
            // The parent link was cleared but the allocator refused the live->detached
            // transition. Restore the link; if that write also fails, preserve the unlinked
            // frame identity in the quarantine sink and make the removal terminal.
            if !table.set_entry_release(self.memory, index, entry) {
                self.allocator.quarantine_table(child.phys());
                detached.mark_failed();
            }
            return;
        };
        if detached.push_within_capacity(child.phys(), virt.data()) {
            // Dropping the detach token leaves the frame detached under the collection's
            // ownership until validated completion.
            let _ = token;
            return;
        }
        // Capacity was checked immediately above; a failed push must not lose the frame.
        // Reattach the frame, and if that or the parent-link restoration fails, quarantine the
        // exact unlinked identity and close the collection to completion.
        if self.allocator.table_reattached(child.phys(), token) {
            if !table.set_entry_release(self.memory, index, entry) {
                self.allocator.quarantine_table(child.phys());
                detached.mark_failed();
            }
        } else {
            self.allocator.quarantine_table(child.phys());
            detached.mark_failed();
        }
    }

    fn quarantine_tables(&mut self, tables: &mut [Option<PendingTable<A>>; 3]) {
        for slot in tables.iter_mut() {
            if let Some(mut entry) = slot.take() {
                // No token can return a published/admitted frame to construction ownership.
                entry.token.take();
                self.allocator.quarantine_table(entry.frame);
            }
        }
    }

    fn free_unlinked(&mut self, tables: &mut [Option<PendingTable<A>>; 3]) {
        for slot in tables.iter_mut() {
            if let Some(mut entry) = slot.take()
                && let Some(token) = entry.token.take()
            {
                self.allocator.free_unlinked(entry.frame, token);
            }
        }
    }

    fn zero_frame(&self, frame: PhysAddr) -> Result<(), MapError> {
        let pointer = self.memory.phys_to_virt(frame);
        if pointer.is_null() {
            return Err(MapError::OutOfFrames);
        }
        // SAFETY: `PhysMemory` guarantees a writable 4 KiB frame at `frame`.
        unsafe {
            core::ptr::write_bytes(pointer, 0, crate::PAGE_SIZE as usize);
        }
        Ok(())
    }

    fn frame_pointer(&self, frame: PhysAddr) -> Result<*mut AtomicU64, MapError> {
        let pointer = self.memory.phys_to_virt(frame);
        if pointer.is_null() {
            return Err(MapError::OutOfFrames);
        }
        Ok(pointer.cast::<AtomicU64>())
    }
}

/// Granularity of a leaf at `level`.
fn page_size_for_level(level: u8) -> PageSize {
    match level {
        0 => PageSize::Size4K,
        1 => PageSize::Size2M,
        _ => PageSize::Size1G,
    }
}

#[cfg(test)]
#[path = "mapper_ut.rs"]
mod tests;

#[cfg(test)]
#[path = "exception_ownership_ut.rs"]
mod exception_ownership_tests;

const _: () = {
    assert!(crate::arch::x86_64::PAGE_SHIFT == 12);
    assert!(crate::arch::x86_64::PAGE_LEVELS == 4);
    assert!(crate::arch::aarch64::PAGE_LEVELS == 4);
    assert!(crate::arch::x86_64::entry_address((1u64 << 12) | 1) == 1 << 12);
    assert!(crate::arch::x86_64::entry_flags((1u64 << 12) | 1) == 1);
    assert!(crate::page::ENTRY_PRESENT == 1);
    assert!(crate::page::ENTRY_HUGE == 0x80);
};
