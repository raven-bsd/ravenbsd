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
    Aarch64Encoding, DETACHED_TABLES_CAPACITY, DetachedTables, Encoding, Entry, FreshFrameOutcome,
    FreshMap, Mapper, MappingStats, NewAddressSpace, PageFlags, PageList, PageSize, PageTable,
    Publications, UnmapRange, X86_64Encoding, mapping_stats,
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
///
/// Table frames are allocated under an exclusive construction token. The token is consumed by
/// [`Self::free_unlinked`] for unpublished unwind, by [`Self::table_linked`] for prepublication
/// admission and by [`Self::table_published`] before the frame becomes reachable through a parent
/// link. Caller-fabricated physical addresses or tokens cannot regain construction ownership once
/// the token has been consumed.
pub trait FrameAllocator {
    /// Opaque ownership proof for one unpublished construction allocation.
    ///
    /// Host models may use a zero-sized default token; the kernel uses a private token bound to
    /// the frame and phase. Tokens are consumed by value and must not be `Copy`.
    type Token: Default;

    /// Allocate one ordinary 4 KiB frame.
    fn allocate(&mut self) -> Option<PhysAddr>;

    /// Return a frame previously returned by [`FrameAllocator::allocate`].
    ///
    /// The mapper uses [`Self::free_unlinked`] for never-linked construction cleanup; kernel
    /// allocators enforce table ownership on both paths.
    fn free(&mut self, frame: PhysAddr);

    /// Allocate one page-table frame with an exclusive construction token.
    fn allocate_table(&mut self) -> Option<(PhysAddr, Self::Token)> {
        self.allocate().map(|frame| (frame, Self::Token::default()))
    }

    /// Return a never-linked construction frame, consuming its exclusive token.
    ///
    /// The default forwards to [`Self::free`] so host models and existing allocators keep their
    /// original accounting. The kernel implementation confines construction unwind to the token's
    /// outstanding unpublished frame.
    fn free_unlinked(&mut self, frame: PhysAddr, _token: Self::Token) {
        self.free(frame);
    }

    /// Admit a construction frame before publication.
    ///
    /// Consumes the construction token and returns an admission token that may be rolled back
    /// once before publication. Returning an error returns the still-construction token.
    fn table_linked(
        &mut self,
        _frame: PhysAddr,
        token: Self::Token,
    ) -> Result<Self::Token, (PhysAddr, Self::Token)> {
        Ok(token)
    }

    /// Roll back a prepublication admission, recovering the construction token.
    ///
    /// After [`Self::table_published`] the admission token is gone and the frame can never
    /// return to construction ownership.
    fn table_unlinked(
        &mut self,
        _frame: PhysAddr,
        token: Self::Token,
    ) -> Result<Self::Token, (PhysAddr, Self::Token)> {
        Ok(token)
    }

    /// Consume the admission right before a parent link publishes the frame.
    fn table_published(&mut self, _frame: PhysAddr, _token: Self::Token) -> bool {
        true
    }

    /// Notify the allocator that an attached live table frame is being detached.
    ///
    /// The returned token is required to roll the detachment back with
    /// [`Self::table_reattached`]; dropping it leaves the frame detached for the collection.
    fn table_detached(&mut self, _frame: PhysAddr) -> Option<Self::Token> {
        Some(Self::Token::default())
    }

    /// Undo a just-attempted detachment using its exclusive token.
    fn table_reattached(&mut self, _frame: PhysAddr, _token: Self::Token) -> bool {
        true
    }

    /// Retain a page-table frame whose construction or publication failed after it could no
    /// longer be returned through construction ownership.
    ///
    /// The allocator must preserve the exact frame identity in its fail-stop quarantine ledger;
    /// it must not return the frame to the free pool. The default is a no-op for host models
    /// that do not inject post-publication failures.
    fn quarantine_table(&mut self, _frame: PhysAddr) {}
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
    /// An intermediate page-table entry could not be read; mapping state is uncertain.
    UnreadableTable,
    /// A fresh-map rollback could not prove every installed leaf was removed.
    RollbackIncomplete,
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
            MapError::UnreadableTable => f.write_str("page-table entry could not be read"),
            MapError::RollbackIncomplete => {
                f.write_str("fresh-map rollback could not prove the leaf was removed")
            }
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
