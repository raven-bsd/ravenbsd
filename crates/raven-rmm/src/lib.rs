// SPDX-License-Identifier: MIT
// Copyright (c) 2017 Jeremy Soller
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Page-table mapping for RavenBSD.
//!
//! This crate is a port and trim of Redox's `rmm`. The original architecture-generic table,
//! entry and mapper machinery is kept; the buddy/bump allocators, the emulated architecture and
//! its own backends are dropped. Callers supply physical memory access, frame allocation and TLB
//! flushing through the three traits below so the mapper is host-testable.
//!
//! Descriptor bits are behind the [`Encoding`] trait: [`X86_64Encoding`] is the historical S06
//! behaviour and [`Aarch64Encoding`] implements the ARMv8-A 4 KiB-granule format added in S14a.
//! riscv64 (S19) will add its own backend.

#![no_std]

extern crate alloc;

pub mod arch;
pub mod page;

pub use arch::x86_64::{
    ENTRY_ADDRESS_WIDTH, PAGE_ENTRIES, PAGE_ENTRY_SHIFT, PAGE_LEVELS, PAGE_SHIFT, PAGE_SIZE,
    PHYS_ADDR_MASK, entry_address, entry_flags, is_canonical,
};
pub use page::{
    Aarch64Encoding, DETACHED_TABLES_CAPACITY, DetachedTables, Encoding, Entry, FreshMap, Mapper,
    MappingStats, PageFlags, PageList, PageSize, PageTable, Publications, UnmapRange,
    X86_64Encoding, mapping_stats,
};

use core::fmt;

/// A physical address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct PhysAddr(pub u64);

impl PhysAddr {
    /// Build a physical address.
    pub const fn new(address: u64) -> Self {
        Self(address)
    }

    /// The numeric address.
    pub const fn data(self) -> u64 {
        self.0
    }

    /// True when the address fits the 52-bit physical-address field of a 4-level PTE.
    pub const fn is_encodable(self) -> bool {
        self.0 <= PHYS_ADDR_MASK
    }

    /// Add `offset`, returning `None` on overflow.
    pub const fn checked_add(self, offset: u64) -> Option<Self> {
        match self.0.checked_add(offset) {
            Some(address) => Some(Self(address)),
            None => None,
        }
    }
}

/// A virtual address.
///
/// Constructors reject non-canonical values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct VirtAddr(u64);

impl VirtAddr {
    /// Build a canonical virtual address.
    ///
    /// The check is the x86-64 48-bit rule. aarch64 TTBR0/TTBR1 48-bit addresses in the
    /// `0x0000_8000_0000_0000..0xFFFF_7FFF_FFFF_FFFF` band are legal there but rejected here;
    /// aarch64 callers that need such addresses must validate canonicity themselves (per the
    /// active [`Encoding`]) and use [`VirtAddr::new_raw`].
    pub const fn new(address: u64) -> Option<Self> {
        if is_canonical(address) {
            Some(Self(address))
        } else {
            None
        }
    }

    /// Build a virtual address without a canonicity check.
    ///
    /// The caller must have validated the address for the architecture it targets; the mapper
    /// re-checks with its [`Encoding`] before use.
    pub const fn new_raw(address: u64) -> Option<Self> {
        if address == u64::MAX {
            // Reserved as the crate's "invalid address" sentinel.
            return None;
        }
        Some(Self(address))
    }

    /// The numeric address.
    pub const fn data(self) -> u64 {
        self.0
    }

    /// True for canonical x86-64 four-level addresses.
    pub const fn is_canonical(self) -> bool {
        is_canonical(self.0)
    }

    /// True in the upper (kernel) canonical half.
    pub const fn is_kernel(self) -> bool {
        (self.0 as i64) < 0
    }

    /// Add `offset`, returning `None` on overflow or when the result is non-canonical.
    pub const fn checked_add(self, offset: u64) -> Option<Self> {
        match self.0.checked_add(offset) {
            Some(address) => Self::new(address),
            None => None,
        }
    }
}

/// A source of zeroed page-table frames.
pub trait FrameAllocator {
    /// Allocate one 4 KiB frame. The frame contents are not trusted.
    fn allocate(&mut self) -> Option<PhysAddr>;

    /// Return a frame previously returned by [`FrameAllocator::allocate`].
    ///
    /// The mapper uses [`Self::free_unlinked`] for never-linked construction cleanup; kernel
    /// allocators enforce table ownership on both paths.
    fn free(&mut self, frame: PhysAddr);

    /// Return a never-linked construction frame after a mapper allocation/link failure.
    ///
    /// The default forwards to [`Self::free`] so host models and existing allocators keep their
    /// original accounting. The kernel implementation overrides this to confine construction
    /// unwind to frames that were never published or detached.
    fn free_unlinked(&mut self, frame: PhysAddr) {
        self.free(frame);
    }

    /// Close construction ownership before the mapper publishes a parent link to this frame.
    ///
    /// Returning false aborts publication; the mapper reverts previously admitted frames and
    /// unwinds only those that remain construction-owned.
    fn table_linked(&mut self, _frame: PhysAddr) -> bool {
        true
    }

    /// Revert a construction-right revocation that happened before publication.
    fn table_unlinked(&mut self, _frame: PhysAddr) -> bool {
        true
    }

    /// Notify the allocator that an attached table frame is being detached into a removal owner.
    ///
    /// Returning false leaves the table attached; the kernel implementation enforces its table
    /// ownership state machine here.
    fn table_detached(&mut self, _frame: PhysAddr) -> bool {
        true
    }

    /// Undo a just-attempted detachment when linking the detached collection fails.
    fn table_reattached(&mut self, _frame: PhysAddr) {}
}

/// Access to physical memory through a direct map.
///
/// Implementations must return a non-null, writable pointer to the 4 KiB frame at `phys` for the
/// lifetime of the mapper. The page-table walker reads these frames, so writes through the
/// pointer must be visible to the CPU (a normal cached mapping is fine).
pub trait PhysMemory {
    /// Translate a physical address to a pointer in the direct map.
    fn phys_to_virt(&self, phys: PhysAddr) -> *mut u8;
}

/// Invalidate TLB entries after a mapping change.
pub trait TlbFlusher {
    /// Invalidate one virtual page.
    fn flush(&mut self, virt: VirtAddr);

    /// Invalidate `len` bytes starting at `start`.
    ///
    /// The default keeps the per-page fallback for backends that cannot prove a range flush is
    /// safe. An implementation with a range instruction overrides this so a batch pays one
    /// invalidation sequence instead of one per leaf (FreeBSD `pmap_invalidate_range`).
    fn flush_range(&mut self, start: VirtAddr, len: u64) {
        let end = start.data().saturating_add(len);
        let mut address = start.data() & !(crate::PAGE_SIZE - 1);
        while address < end {
            if let Some(virt) = VirtAddr::new_raw(address) {
                self.flush(virt);
            }
            address = address.saturating_add(crate::PAGE_SIZE);
        }
    }

    /// Invalidate the whole TLB.
    fn flush_all(&mut self);
}

/// Why a mapping operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    /// A virtual or physical address is outside the encodable range.
    NotCanonical,
    /// The address does not meet the alignment required by the page size.
    Misaligned,
    /// A page is already mapped at the target.
    AlreadyMapped,
    /// No page is mapped at the target.
    NotMapped,
    /// The requested flags would make a page writable and executable.
    WriteExecute,
    /// The frame allocator ran out of frames.
    OutOfFrames,
    /// A huge page or a subtable conflicts with the requested mapping.
    HugePageConflict,
    /// The caller asked to map physical RAM as device memory (or vice versa).
    NotDeviceMemory,
    /// A user-accessible mapping was requested outside the user virtual-address half.
    UserKernelSplit,
    /// A retiring removal was bound to a different root, a different range, or was sealed.
    RemovalBinding,
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MapError::NotCanonical => f.write_str("address is not encodable"),
            MapError::Misaligned => f.write_str("address is not aligned for the page size"),
            MapError::AlreadyMapped => f.write_str("page is already mapped"),
            MapError::NotMapped => f.write_str("page is not mapped"),
            MapError::WriteExecute => f.write_str("refusing a writable executable page"),
            MapError::OutOfFrames => f.write_str("out of page-table frames"),
            MapError::HugePageConflict => f.write_str("huge page conflicts with the mapping"),
            MapError::NotDeviceMemory => f.write_str("refusing to map RAM as device memory"),
            MapError::UserKernelSplit => f.write_str("user mapping outside the user half"),
            MapError::RemovalBinding => f.write_str("table removal does not match its bound owner"),
        }
    }
}

/// Round `value` down to a page boundary.
pub const fn page_align_down(value: u64) -> u64 {
    value & !(PAGE_SIZE - 1)
}

/// Round `value` up to a page boundary, returning `None` on overflow.
pub const fn page_align_up(value: u64) -> Option<u64> {
    match value.checked_add(PAGE_SIZE - 1) {
        Some(rounded) => Some(rounded & !(PAGE_SIZE - 1)),
        None => None,
    }
}
