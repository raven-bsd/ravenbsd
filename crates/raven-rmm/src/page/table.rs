// SPDX-License-Identifier: MIT
// Copyright (c) 2017 Jeremy Soller
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! A view of one 4 KiB page table reached through the direct map.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{PAGE_ENTRIES, PAGE_ENTRY_SHIFT, PAGE_SHIFT};
use crate::{Entry, PhysAddr, PhysMemory, VirtAddr};

/// One page table at a known level (0 = PT, 3 = PML4).
#[derive(Clone, Copy, Debug)]
pub struct PageTable {
    phys: PhysAddr,
    level: u8,
}

impl PageTable {
    /// Build a table view.
    ///
    /// `level` must be 0..=3 and `phys` must be a 4 KiB-aligned frame.
    pub const fn new(phys: PhysAddr, level: u8) -> Self {
        Self { phys, level }
    }

    /// Physical address of the table.
    pub const fn phys(self) -> PhysAddr {
        self.phys
    }

    /// Paging level.
    pub const fn level(self) -> u8 {
        self.level
    }

    /// Index selected by `virt` in this level.
    pub const fn index_of(self, virt: VirtAddr) -> usize {
        let shift = PAGE_SHIFT + (self.level as usize) * PAGE_ENTRY_SHIFT;
        ((virt.data() >> shift) as usize) & (PAGE_ENTRIES - 1)
    }

    /// Read entry `index`, or `None` when the direct map cannot reach the table.
    ///
    /// This relaxed access is for descriptor reads that do not publish or traverse a
    /// child-table link. Walkers that dereference a child table must use [`Self::entry_acquire`]
    /// for the parent link first.
    pub fn entry<M: PhysMemory>(self, memory: &M, index: usize) -> Option<Entry> {
        if index >= PAGE_ENTRIES {
            return None;
        }
        let pointer = self.entry_pointer(memory, index)?;
        // SAFETY: `PhysMemory` guarantees the table frame is mapped writable and readable; the
        // index is in bounds and an entry is 8 bytes at an 8-byte-aligned address. Atomic
        // relaxed access keeps concurrent software readers and page-table writers free of a
        // Rust data race; architectural ordering is supplied by the TLB/retirement barriers.
        Some(Entry::from_raw(unsafe {
            (*pointer).load(Ordering::Relaxed)
        }))
    }

    /// Read entry `index` with acquire ordering before following its child-table link.
    ///
    /// A matching release publication in [`Self::set_entry_release`] makes the child frame's
    /// zero initialization and descriptor writes happen-before this load and every subsequent
    /// descriptor read in that child (including sibling slots the writer left zeroed).
    pub fn entry_acquire<M: PhysMemory>(self, memory: &M, index: usize) -> Option<Entry> {
        if index >= PAGE_ENTRIES {
            return None;
        }
        let pointer = self.entry_pointer(memory, index)?;
        // SAFETY: same frame and alignment invariants as `entry`; acquire orders the child
        // table's initialization after the parent-link publication observed by this load.
        Some(Entry::from_raw(unsafe {
            (*pointer).load(Ordering::Acquire)
        }))
    }

    /// Write entry `index`; returns false when the index or direct map is invalid.
    pub fn set_entry<M: PhysMemory>(self, memory: &M, index: usize, entry: Entry) -> bool {
        if index >= PAGE_ENTRIES {
            return false;
        }
        let Some(pointer) = self.entry_pointer(memory, index) else {
            return false;
        };
        // SAFETY: `PhysMemory` guarantees the table frame is mapped writable; the index is in
        // bounds and the pointer is 8-byte aligned. Atomic relaxed access keeps concurrent
        // software readers and page-table writers free of a Rust data race.
        unsafe {
            (*pointer).store(entry.raw(), Ordering::Relaxed);
        }
        true
    }

    /// Publish an initialized child table through its parent link with release ordering.
    ///
    /// The caller must have completed every initialization write to the child frame (including
    /// zeroing all slots and installing any leaf descriptor) before this store. A concurrent
    /// walker that observes the link through [`Self::entry_acquire`] then has a Rust
    /// happens-before edge to every such write, including reads of untouched sibling slots.
    pub fn set_entry_release<M: PhysMemory>(self, memory: &M, index: usize, entry: Entry) -> bool {
        if index >= PAGE_ENTRIES {
            return false;
        }
        let Some(pointer) = self.entry_pointer(memory, index) else {
            return false;
        };
        // SAFETY: same frame, bounds and alignment invariants as `set_entry`; release publishes
        // the fully initialized child frame before its parent link becomes visible.
        unsafe {
            (*pointer).store(entry.raw(), Ordering::Release);
        }
        true
    }

    /// Descend into the child table at `index`.
    pub fn next<M: PhysMemory>(self, memory: &M, index: usize) -> Option<Self> {
        if self.level == 0 {
            return None;
        }
        let entry = self.entry_acquire(memory, index)?;
        if !entry.is_present() || entry.is_huge() {
            return None;
        }
        let child = entry.address();
        if !child.0.is_multiple_of(crate::PAGE_SIZE) {
            return None;
        }
        Some(Self::new(child, self.level - 1))
    }

    /// True when no entry in this table is present.
    pub fn is_empty<M: PhysMemory>(self, memory: &M) -> bool {
        // An unreadable table is not proven empty; never free it.
        self.entries(memory, 0, PAGE_ENTRIES)
            .is_some_and(|mut entries| entries.all(|entry| !entry.is_present()))
    }

    /// Resolve a contiguous range in one table once. Each descriptor uses a relaxed atomic
    /// read: the hardware can update accessed and dirty bits and software readers can overlap
    /// page-table writers without forming a Rust data race.
    pub(super) fn entries<M: PhysMemory>(
        self,
        memory: &M,
        first: usize,
        count: usize,
    ) -> Option<impl Iterator<Item = Entry> + '_> {
        if first >= PAGE_ENTRIES || count > PAGE_ENTRIES - first {
            return None;
        }
        let base = self.entry_pointer(memory, first)?;
        Some((0..count).map(move |offset| {
            // SAFETY: the range check keeps every aligned u64 inside the same direct-mapped
            // frame, live for the borrow of `memory`. Atomic relaxed access keeps concurrent
            // software readers and hardware/page-table writers race-free in the Rust model.
            let slot = unsafe { &*base.add(offset) };
            Entry::from_raw(slot.load(Ordering::Relaxed))
        }))
    }

    fn entry_pointer<M: PhysMemory>(self, memory: &M, index: usize) -> Option<*const AtomicU64> {
        let base = memory.phys_to_virt(self.phys);
        if base.is_null() {
            return None;
        }
        // SAFETY: the direct-map base points at a 4 KiB frame; the offset stays inside it
        // because `index < PAGE_ENTRIES` and each entry is 8 bytes at an 8-byte alignment.
        Some(unsafe {
            base.add(index * core::mem::size_of::<AtomicU64>())
                .cast::<AtomicU64>()
        })
    }
}

const _: () = assert!(PAGE_ENTRIES == 512);
