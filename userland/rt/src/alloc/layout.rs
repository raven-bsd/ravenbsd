// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Allocation layout arithmetic shared by the mixed-size heap.
//!
//! All mixed-heap blocks are measured in 16-byte units. Every live block has a
//! 16-byte tag immediately before its payload. Placement alignment is computed
//! separately from payload rounding so a large alignment never charges the
//! payload itself.

use core::alloc::Layout;

pub(crate) use raven_abi::PAGE_SIZE;

/// Alignment of every block header, payload, and block size.
pub(crate) const BLOCK_ALIGN: usize = 16;
/// Size of the in-band live/free block header.
pub(crate) const BLOCK_HEADER: usize = 16;
/// A free block must hold its header and two links (32 bytes total).
pub(crate) const MIN_BLOCK: usize = 32;
/// Minimum block size in 16-byte units.
pub(crate) const MIN_BLOCK_UNITS: u32 = (MIN_BLOCK / BLOCK_ALIGN) as u32;
/// The bit reserved in `size_flags` to mark a free block.
pub(crate) const FREE_BIT: u32 = 1 << 31;
/// Largest representable block in 16-byte units (about 32 GiB).
pub(crate) const MAX_BLOCK_UNITS: u32 = FREE_BIT - 1;
/// Largest representable extent length in 16-byte units (64 GiB).
pub(crate) const MAX_EXTENT_UNITS: u32 = u32::MAX;

/// Dedicated direct-mapping threshold preserved from the original allocator.
pub(crate) const LARGE: usize = 64 * 1024;

/// Initial regular mixed-extent length (MEM-03 policy).
pub(crate) const INITIAL_EXTENT: usize = 4 * 1024;
/// Largest adaptive regular mixed-extent length (MEM-03 policy).
pub(crate) const MAX_ADAPTIVE_EXTENT: usize = 32 * 1024;
/// Total retention budget for completely empty mixed extents.
pub(crate) const EMPTY_RETENTION_BUDGET: usize = 64 * 1024;

const _: () = assert!(usize::BITS >= 64);
const _: () = assert!(BLOCK_ALIGN == 16);
const _: () = assert!(BLOCK_HEADER == BLOCK_ALIGN);
const _: () = assert!(MIN_BLOCK == BLOCK_HEADER + 2 * size_of::<usize>());
const _: () = assert!(INITIAL_EXTENT.is_multiple_of(PAGE_SIZE));

/// Round `size` up to `align` (both non-zero, `align` a power of two).
pub(crate) fn round_up(size: usize, align: usize) -> Option<usize> {
    size.checked_add(align - 1)
        .map(|value| value & !(align - 1))
}

/// Convert a validated block-unit count to bytes.
pub(crate) const fn units_to_bytes(units: u32) -> usize {
    (units as usize) << 4
}

/// Convert byte length to units, rejecting non-aligned or unrepresentable values.
pub(crate) fn bytes_to_units(bytes: usize) -> Option<u32> {
    if !bytes.is_multiple_of(BLOCK_ALIGN) {
        return None;
    }
    let units = bytes / BLOCK_ALIGN;
    if units > MAX_EXTENT_UNITS as usize {
        None
    } else {
        Some(units as u32)
    }
}

/// Direct-mapping length for a dedicated allocation, if this layout routes there.
pub(crate) fn dedicated_len(layout: Layout) -> Option<usize> {
    if layout.size() >= LARGE && layout.align() <= PAGE_SIZE {
        round_up(layout.size(), PAGE_SIZE)
    } else {
        None
    }
}

/// True when `layout` takes the dedicated direct-mapping path.
#[cfg(test)]
pub(crate) fn is_dedicated(layout: Layout) -> bool {
    dedicated_len(layout).is_some()
}

/// Total tagged block size in 16-byte units for a mixed-heap allocation.
pub(crate) fn mixed_block_units(layout: Layout) -> Option<u32> {
    let payload = round_up(layout.size().max(1), BLOCK_ALIGN)?;
    let block = payload.checked_add(BLOCK_HEADER)?;
    let units = block / BLOCK_ALIGN;
    if units < MIN_BLOCK_UNITS as usize || units > MAX_BLOCK_UNITS as usize {
        return None;
    }
    Some(units as u32)
}

/// Effective placement alignment for a mixed-heap payload.
pub(crate) fn effective_align(layout: Layout) -> usize {
    layout.align().max(BLOCK_ALIGN)
}

/// Worst leading block offset needed to align a payload after a fresh mapping.
///
/// A fresh mapping is page aligned. With a 16-byte header the block start must
/// satisfy `(base + offset + 16) % align == 0`.
///
/// * `align <= 16`: offset zero.
/// * `align == 32`: the minimal offset 16 cannot hold a 32-byte prefix block,
///   so placement advances to the next aligned payload, leaving 48 bytes.
/// * `align >= 64`: the worst page-aligned base requires `align - 16` bytes,
///   which is itself a representable free prefix.
pub(crate) fn fresh_alignment_slack(align: usize) -> Option<usize> {
    if align <= BLOCK_ALIGN {
        Some(0)
    } else if align == 32 {
        Some(48)
    } else {
        align.checked_sub(BLOCK_HEADER)
    }
}

/// Minimum mapping length sufficient for `layout` on an empty extent.
///
/// Returns `None` when the required extent cannot be represented by the
/// 16-byte-unit boundary tags (its high size bit is reserved for `FREE_BIT`).
/// Checking this before mapping prevents avoidable map calls and cache drains.
pub(crate) fn minimum_extent_len(layout: Layout) -> Option<usize> {
    let units = mixed_block_units(layout)?;
    let block = units_to_bytes(units);
    let align = effective_align(layout);
    let slack = fresh_alignment_slack(align)?;
    let len = round_up(block.checked_add(slack)?, PAGE_SIZE)?;
    (validate_extent_len(len) == Some(len)).then_some(len)
}

/// Round a requested extent length up to a page and validate representability.
pub(crate) fn validate_extent_len(len: usize) -> Option<usize> {
    let len = round_up(len, PAGE_SIZE)?;
    let units = len / BLOCK_ALIGN;
    if len < MIN_BLOCK
        || !len.is_multiple_of(PAGE_SIZE)
        || units > MAX_EXTENT_UNITS as usize
        || units > MAX_BLOCK_UNITS as usize
    {
        return None;
    }
    Some(len)
}

/// Worst prefix/suffix inspection for tests and placement checks.
#[cfg(test)]
pub(crate) fn prefix_for_placement(block_offset: usize, align: usize) -> Option<usize> {
    let payload = block_offset.checked_add(BLOCK_HEADER)?;
    let aligned_payload = round_up(payload, align)?;
    let mut prefix = aligned_payload
        .checked_sub(BLOCK_HEADER)?
        .checked_sub(block_offset)?;
    if prefix != 0 && prefix < MIN_BLOCK {
        prefix = prefix.checked_add(align)?;
    }
    Some(prefix)
}

#[cfg(test)]
#[path = "layout_ut.rs"]
mod tests;
