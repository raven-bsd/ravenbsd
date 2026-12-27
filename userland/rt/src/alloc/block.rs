// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Boundary-tagged block metadata and free-link storage.
//!
//! Every block starts with a 16-byte [`BlockHeader`] followed immediately by
//! its payload. All lengths are in 16-byte units, keeping the metadata compact:
//!
//! * `size_flags`: block length plus the [`FREE_BIT`] flag;
//! * `prev_units`: length of the immediately preceding block in the same extent;
//! * `offset_units`: offset of this block from its owning extent base;
//! * `span_units`: total length of the owning extent.
//!
//! The offset/span pair makes ownership explicit. Coalescing is allowed only
//! when two blocks resolve to the same extent base, so numerically adjacent
//! mappings returned by [`crate::alloc::PageSource`] never merge.
//!
//! Free blocks use the first 16 bytes of payload storage for intrusive
//! prev/next links. The links are only meaningful while the block is in a bin
//! or the empty-extent list.

use core::mem::size_of;

use super::layout::{
    BLOCK_ALIGN, BLOCK_HEADER, FREE_BIT, MAX_BLOCK_UNITS, MIN_BLOCK, MIN_BLOCK_UNITS, round_up,
    units_to_bytes,
};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlockHeader {
    pub(crate) size_flags: u32,
    pub(crate) prev_units: u32,
    pub(crate) offset_units: u32,
    pub(crate) span_units: u32,
}

const _: () = assert!(size_of::<BlockHeader>() == BLOCK_HEADER);

impl BlockHeader {
    pub(crate) const fn new(
        size_units: u32,
        prev_units: u32,
        offset_units: u32,
        span_units: u32,
        free: bool,
    ) -> Self {
        Self {
            size_flags: size_units | if free { FREE_BIT } else { 0 },
            prev_units,
            offset_units,
            span_units,
        }
    }

    pub(crate) const fn size_units(&self) -> u32 {
        self.size_flags & !FREE_BIT
    }

    pub(crate) const fn is_free(&self) -> bool {
        self.size_flags & FREE_BIT != 0
    }

    pub(crate) fn set_free(&mut self, free: bool) {
        if free {
            self.size_flags |= FREE_BIT;
        } else {
            self.size_flags &= !FREE_BIT;
        }
    }

    pub(crate) fn set_size_units(&mut self, units: u32) {
        debug_assert!((MIN_BLOCK_UNITS..=MAX_BLOCK_UNITS).contains(&units));
        self.size_flags = (self.size_flags & FREE_BIT) | units;
    }

    pub(crate) const fn size_bytes(&self) -> usize {
        units_to_bytes(self.size_units())
    }

    pub(crate) const fn prev_bytes(&self) -> usize {
        units_to_bytes(self.prev_units)
    }

    pub(crate) const fn offset_bytes(&self) -> usize {
        units_to_bytes(self.offset_units)
    }

    pub(crate) const fn span_bytes(&self) -> usize {
        units_to_bytes(self.span_units)
    }

    pub(crate) const fn is_whole_extent(&self) -> bool {
        self.offset_units == 0 && self.size_units() == self.span_units
    }

    pub(crate) fn is_valid(&self) -> bool {
        let size = self.size_units();
        (MIN_BLOCK_UNITS..=MAX_BLOCK_UNITS).contains(&size)
            && self.span_units >= size
            && self.span_units >= MIN_BLOCK_UNITS
            && self
                .offset_units
                .checked_add(size)
                .is_some_and(|end| end <= self.span_units)
            && self.prev_units <= self.offset_units
            && (self.offset_units == 0) == (self.prev_units == 0)
    }

    #[cfg(test)]
    pub(crate) const fn end_units(&self) -> Option<u32> {
        self.offset_units.checked_add(self.size_units())
    }

    #[cfg(test)]
    pub(crate) fn is_last(&self) -> bool {
        self.end_units() == Some(self.span_units)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FreeLinks {
    pub(crate) prev: *mut u8,
    pub(crate) next: *mut u8,
}

const _: () = assert!(size_of::<FreeLinks>() == BLOCK_HEADER);

/// Read a block header.
///
/// # Safety
///
/// `block` must point to an initialized block header inside a live mapping.
pub(crate) unsafe fn read_header(block: *mut u8) -> BlockHeader {
    debug_assert!(block.addr().is_multiple_of(BLOCK_ALIGN));
    // SAFETY: the caller guarantees a live, initialized header at `block`.
    let header = unsafe { block.cast::<BlockHeader>().read() };
    debug_assert!(header.is_valid(), "corrupt allocator block header");
    header
}

/// Write a block header.
///
/// # Safety
///
/// `block` must point to a writable block header inside a live mapping.
pub(crate) unsafe fn write_header(block: *mut u8, header: BlockHeader) {
    debug_assert!(block.addr().is_multiple_of(BLOCK_ALIGN));
    debug_assert!(
        header.is_valid(),
        "invalid allocator block header: {header:?}"
    );
    // SAFETY: the caller guarantees writable header storage at `block`.
    unsafe { block.cast::<BlockHeader>().write(header) };
}

/// Read free-list links from a free block's payload area.
///
/// # Safety
///
/// `block` must be a free block in the same mapping and at least `MIN_BLOCK`
/// bytes long.
pub(crate) unsafe fn read_links(block: *mut u8) -> FreeLinks {
    // SAFETY: free blocks always reserve their first 16 payload bytes for links.
    unsafe { block.add(BLOCK_HEADER).cast::<FreeLinks>().read() }
}

/// Write free-list links into a free block's payload area.
///
/// # Safety
///
/// `block` must be a free block in the same mapping and at least `MIN_BLOCK`
/// bytes long.
pub(crate) unsafe fn write_links(block: *mut u8, links: FreeLinks) {
    // SAFETY: free blocks always reserve their first 16 payload bytes for links.
    unsafe { block.add(BLOCK_HEADER).cast::<FreeLinks>().write(links) };
}

/// Return the payload address immediately after a block header.
///
/// # Safety
///
/// `block` must point inside a live mapping with at least a header present.
pub(crate) unsafe fn payload_ptr(block: *mut u8) -> *mut u8 {
    // SAFETY: every block has a 16-byte header inside its mapping.
    unsafe { block.add(BLOCK_HEADER) }
}

/// Recover the block header address from a live payload pointer.
///
/// # Safety
///
/// `payload` must have been returned by the mixed heap with a 16-byte header
/// immediately before it.
pub(crate) unsafe fn block_from_payload(payload: *mut u8) -> *mut u8 {
    // SAFETY: the allocator always reserves BLOCK_HEADER bytes before payloads.
    unsafe { payload.sub(BLOCK_HEADER) }
}

/// Next block in the same extent, if any.
///
/// # Safety
///
/// `block` and `header` must describe a live block inside one extent.
pub(crate) unsafe fn next_block(block: *mut u8, header: &BlockHeader) -> Option<*mut u8> {
    let end = header.offset_units.checked_add(header.size_units())?;
    if end < header.span_units {
        // SAFETY: the next block starts inside the same live mapping.
        Some(unsafe { block.add(header.size_bytes()) })
    } else {
        None
    }
}

/// Previous block in the same extent, if any.
///
/// # Safety
///
/// `block` and `header` must describe a live block inside one extent and the
/// `prev_units` value must be valid allocator metadata.
pub(crate) unsafe fn prev_block(block: *mut u8, header: &BlockHeader) -> Option<*mut u8> {
    if header.prev_units == 0 {
        None
    } else {
        // SAFETY: the previous block starts inside the same live mapping.
        Some(unsafe { block.sub(header.prev_bytes()) })
    }
}

/// Reconstruct the owning extent base pointer from a block header.
///
/// # Safety
///
/// The header's `offset_units` must describe the block's position inside a
/// live mapping whose base is still owned by the allocator.
#[cfg(test)]
pub(crate) unsafe fn extent_base(block: *mut u8, header: &BlockHeader) -> *mut u8 {
    // SAFETY: offset_bytes is within the same live allocation as `block`.
    unsafe { block.sub(header.offset_bytes()) }
}

/// True when `right` is the immediately following block of `left` in the
/// same independently owned extent. Addresses in different extents never
/// satisfy this even when separate mappings happen to be numerically adjacent.
pub(crate) fn same_extent(
    left_block: *mut u8,
    left: &BlockHeader,
    right_block: *mut u8,
    right: &BlockHeader,
) -> bool {
    if left.span_units != right.span_units {
        return false;
    }
    if left.offset_units.checked_add(left.size_units()) != Some(right.offset_units) {
        return false;
    }
    let Some(right_addr) = (right_block as usize).checked_sub(right.offset_bytes()) else {
        return false;
    };
    let Some(left_addr) = (left_block as usize).checked_sub(left.offset_bytes()) else {
        return false;
    };
    // Both expressions must resolve to the same extent base, which also proves
    // the two blocks are physically adjacent inside one mapping.
    left_addr == right_addr
        && left_addr
            .checked_add(left.offset_bytes())
            .is_some_and(|base| base == left_block as usize)
        && (left_block as usize).checked_add(left.size_bytes()) == Some(right_block as usize)
}

/// Compute the block-start offset relative to `block_addr` that yields an
/// aligned payload while leaving a representable prefix (zero or >= 32 bytes).
pub(crate) fn aligned_block_offset(block_addr: usize, align: usize) -> Option<(usize, usize)> {
    let payload = block_addr.checked_add(BLOCK_HEADER)?;
    let aligned_payload = round_up(payload, align)?;
    let mut prefix = aligned_payload
        .checked_sub(BLOCK_HEADER)?
        .checked_sub(block_addr)?;
    if prefix != 0 && prefix < MIN_BLOCK {
        prefix = prefix.checked_add(align)?;
    }
    let start = block_addr.checked_add(prefix)?;
    Some((prefix, start))
}

#[cfg(test)]
#[path = "block_ut.rs"]
mod tests;
