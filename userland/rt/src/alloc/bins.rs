// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bitmap-indexed segregated free lists (Policy A).
//!
//! Blocks below 8 units use one bin per exact size. Larger blocks use four
//! bins per power of two:
//!
//! ```text
//! b = floor(log2(units)) - 2
//! bin = 4 * b + (units >> b)
//! ```
//!
//! The 48 heads cover the regular mixed-size range up to 128 KiB; larger
//! exceptional-alignment blocks share the top bin. A single `u64` mask makes
//! "next nonempty bin" a trailing-zero lookup. Every bin is doubly linked and
//! unlink/insert are constant time.

use core::ptr;

use super::block::{FreeLinks, read_links, write_links};
use super::layout::MIN_BLOCK_UNITS;

/// Number of segregated free-list heads.
pub(crate) const BIN_COUNT: usize = 48;
const MASK_LIMIT: u64 = if BIN_COUNT == 64 {
    u64::MAX
} else {
    (1u64 << BIN_COUNT) - 1
};

/// Compute the bin for a block size expressed in 16-byte units.
pub(crate) fn bin_index(units: u32) -> usize {
    debug_assert!(units >= MIN_BLOCK_UNITS);
    if units < 8 {
        units as usize
    } else {
        let b = 31 - units.leading_zeros() - 2;
        let index = (4 * b + (units >> b)) as usize;
        index.min(BIN_COUNT - 1)
    }
}

/// Lower-bound units represented by a bin, used by unit tests.
#[cfg(test)]
pub(crate) fn bin_lower_units(bin: usize) -> u32 {
    if bin >= BIN_COUNT {
        u32::MAX
    } else if bin < 8 {
        bin as u32
    } else {
        let b = (bin / 4 - 1) as u32;
        let low_shift = (bin % 4) as u32 + 4;
        low_shift << b
    }
}

pub(crate) struct Bins {
    heads: [*mut u8; BIN_COUNT],
    mask: u64,
}

impl Bins {
    pub(crate) const fn new() -> Self {
        Self {
            heads: [ptr::null_mut(); BIN_COUNT],
            mask: 0,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.mask == 0
    }

    pub(crate) fn head(&self, bin: usize) -> *mut u8 {
        if bin < BIN_COUNT {
            self.heads[bin]
        } else {
            ptr::null_mut()
        }
    }

    pub(crate) fn next_nonempty_bin(&self, from_bin: usize) -> Option<usize> {
        if from_bin >= BIN_COUNT {
            return None;
        }
        let masked = self.mask & (!0u64 << from_bin);
        if masked == 0 {
            None
        } else {
            Some(masked.trailing_zeros() as usize)
        }
    }

    /// Insert a free block at the head of its size bin.
    ///
    /// # Safety
    ///
    /// `block` must be a live free block of `size_units` 16-byte units with
    /// enough payload space for intrusive links and not currently linked.
    pub(crate) unsafe fn insert(&mut self, block: *mut u8, size_units: u32) {
        debug_assert!(size_units >= MIN_BLOCK_UNITS);
        let bin = bin_index(size_units);
        let old = self.heads[bin];
        if !old.is_null() {
            // SAFETY: `old` is the linked head of this bin.
            let mut old_links = unsafe { read_links(old) };
            old_links.prev = block;
            // SAFETY: `old` remains a live free block in this bin.
            unsafe { write_links(old, old_links) };
        }
        // SAFETY: the caller transferred `block` to the free list.
        unsafe {
            write_links(
                block,
                FreeLinks {
                    prev: ptr::null_mut(),
                    next: old,
                },
            )
        };
        self.heads[bin] = block;
        self.mask |= 1u64 << bin;
    }

    /// Remove a free block from its size bin in constant time.
    ///
    /// # Safety
    ///
    /// `block` must currently be linked in the bin selected by `size_units`.
    pub(crate) unsafe fn remove(&mut self, block: *mut u8, size_units: u32) {
        let bin = bin_index(size_units);
        // SAFETY: caller guarantees `block` is linked in this bin.
        let links = unsafe { read_links(block) };
        let previous = links.prev;
        let next = links.next;
        if previous.is_null() {
            debug_assert_eq!(self.heads[bin], block);
            self.heads[bin] = next;
            if next.is_null() {
                self.mask &= !(1u64 << bin);
            }
        } else {
            // SAFETY: `previous` is the live predecessor in this bin.
            let mut previous_links = unsafe { read_links(previous) };
            debug_assert_eq!(previous_links.next, block);
            previous_links.next = next;
            // SAFETY: `previous` remains linked in this bin.
            unsafe { write_links(previous, previous_links) };
        }
        if !next.is_null() {
            // SAFETY: `next` is the live successor in this bin.
            let mut next_links = unsafe { read_links(next) };
            debug_assert_eq!(next_links.prev, block);
            next_links.prev = previous;
            // SAFETY: `next` remains linked in this bin.
            unsafe { write_links(next, next_links) };
        }
        // SAFETY: `block` is detached; clearing links catches stale unlinks.
        unsafe {
            write_links(
                block,
                FreeLinks {
                    prev: ptr::null_mut(),
                    next: ptr::null_mut(),
                },
            )
        };
        debug_assert!(self.mask & !MASK_LIMIT == 0);
    }

    /// Remove every bin head, used when an allocator is reset in tests.
    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.heads = [ptr::null_mut(); BIN_COUNT];
        self.mask = 0;
    }

    #[cfg(test)]
    pub(crate) fn mask(&self) -> u64 {
        self.mask
    }
}

/// Convert a block unit size to bytes for diagnostics and tests.
#[cfg(test)]
pub(crate) fn block_bytes(units: u32) -> usize {
    super::layout::units_to_bytes(units)
}

#[cfg(test)]
#[path = "bins_ut.rs"]
mod tests;
