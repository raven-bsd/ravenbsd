// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Independently owned memory extents and the empty-extent cache.
//!
//! Each mapping returned by [`PageSource`] is one extent. The first block
//! header at the mapping base carries the extent span and offset zero. A
//! completely free extent consists of a single free block whose offset is zero
//! and whose size equals its span. Such extents leave the bins and live on the
//! intrusive [`EmptyList`] so they can be reused or released without scanning
//! free blocks.

use core::ptr;

use super::PageSource;
use super::block::{BlockHeader, FreeLinks, read_header, read_links, write_header, write_links};
use super::layout::{
    BLOCK_ALIGN, MAX_BLOCK_UNITS, MIN_BLOCK_UNITS, PAGE_SIZE, bytes_to_units, validate_extent_len,
};

/// Result of an attempted mapping release.
///
/// RavenBSD `UNMAP` can reject a range before touching it, or remove the
/// mapping and report `EAGAIN` when TLB revocation is not yet confirmed. The
/// allocator therefore cannot infer mapping retention from an error: any
/// non-[`UnmapOutcome::Released`] result causes the extent to be abandoned and
/// never returned to allocator ownership or retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnmapOutcome {
    /// The kernel confirmed the mapping was removed.
    Released,
    /// The source knows the mapping is still intact, but release failed.
    Failed,
    /// The mapping may or may not have been removed; its address may be reused.
    Uncertain,
}

/// Initialize a freshly mapped extent as one free block.
///
/// # Safety
///
/// `base` must point to a writable page-aligned mapping of `len` bytes owned
/// exclusively by the allocator for the duration of this call.
pub(crate) unsafe fn init_extent(base: *mut u8, len: usize) -> Option<BlockHeader> {
    if base.is_null()
        || !base.addr().is_multiple_of(BLOCK_ALIGN)
        || !base.addr().is_multiple_of(PAGE_SIZE)
        || validate_extent_len(len) != Some(len)
    {
        return None;
    }
    let units = bytes_to_units(len)?;
    if !(MIN_BLOCK_UNITS..=MAX_BLOCK_UNITS).contains(&units) {
        return None;
    }
    let header = BlockHeader::new(units, 0, 0, units, true);
    // SAFETY: the caller owns the whole fresh mapping and `base` has room for
    // the 16-byte header.
    unsafe { write_header(base, header) };
    Some(header)
}

/// Validate that a mapping release points at one whole extent.
///
/// Returns the mapping length to pass to [`PageSource`].
///
/// # Safety
///
/// `block` must point to a live block header owned by the allocator.
#[cfg(test)]
pub(crate) unsafe fn whole_extent_len(block: *mut u8) -> Option<usize> {
    // SAFETY: caller guarantees a live block header.
    let header = unsafe { read_header(block) };
    if header.is_whole_extent() && header.is_free() {
        Some(header.span_bytes())
    } else {
        None
    }
}

/// Intrusive doubly linked list of completely empty mixed-size extents.
pub(crate) struct EmptyList {
    head: *mut u8,
    bytes: usize,
    count: usize,
}

impl EmptyList {
    pub(crate) const fn new() -> Self {
        Self {
            head: ptr::null_mut(),
            bytes: 0,
            count: 0,
        }
    }

    pub(crate) const fn head(&self) -> *mut u8 {
        self.head
    }

    pub(crate) const fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) const fn count(&self) -> usize {
        self.count
    }

    #[cfg(test)]
    pub(crate) const fn is_empty(&self) -> bool {
        self.head.is_null()
    }

    /// Add a whole-extent free block to the head of the cache.
    ///
    /// # Safety
    ///
    /// `block` must be a live, detached whole-extent free block with a valid
    /// header and at least `MIN_BLOCK` bytes of payload link storage.
    pub(crate) unsafe fn insert(&mut self, block: *mut u8) -> Option<usize> {
        // SAFETY: caller guarantees a live whole-extent free block header.
        let header = unsafe { read_header(block) };
        if !header.is_whole_extent() || !header.is_free() {
            return None;
        }
        let len = header.span_bytes();
        let bytes = self.bytes.checked_add(len)?;
        let count = self.count.checked_add(1)?;
        let old = self.head;
        if !old.is_null() {
            // SAFETY: `old` is the live head of the empty-extent list.
            let mut old_links = unsafe { read_links(old) };
            old_links.prev = block;
            // SAFETY: `old` remains on the empty-extent list.
            unsafe { write_links(old, old_links) };
        }
        // SAFETY: `block` is detached and its payload reserves link space.
        unsafe {
            write_links(
                block,
                FreeLinks {
                    prev: ptr::null_mut(),
                    next: old,
                },
            )
        };
        self.head = block;
        self.bytes = bytes;
        self.count = count;
        Some(len)
    }

    /// Remove `block` from the cache and return its mapping length.
    ///
    /// # Safety
    ///
    /// `block` must currently be linked in this empty-extent list.
    pub(crate) unsafe fn remove(&mut self, block: *mut u8) -> usize {
        // SAFETY: caller guarantees a live whole-extent block header.
        let header = unsafe { read_header(block) };
        debug_assert!(header.is_whole_extent() && header.is_free());
        let len = header.span_bytes();
        // SAFETY: `block` is linked in this list.
        let links = unsafe { read_links(block) };
        let previous = links.prev;
        let next = links.next;
        if previous.is_null() {
            debug_assert_eq!(self.head, block);
            self.head = next;
        } else {
            // SAFETY: `previous` is the live predecessor on this list.
            let mut previous_links = unsafe { read_links(previous) };
            debug_assert_eq!(previous_links.next, block);
            previous_links.next = next;
            // SAFETY: `previous` remains on this list.
            unsafe { write_links(previous, previous_links) };
        }
        if !next.is_null() {
            // SAFETY: `next` is the live successor on this list.
            let mut next_links = unsafe { read_links(next) };
            debug_assert_eq!(next_links.prev, block);
            next_links.prev = previous;
            // SAFETY: `next` remains on this list.
            unsafe { write_links(next, next_links) };
        }
        // SAFETY: `block` is detached; clear links to catch stale use.
        unsafe {
            write_links(
                block,
                FreeLinks {
                    prev: ptr::null_mut(),
                    next: ptr::null_mut(),
                },
            )
        };
        self.bytes -= len;
        self.count -= 1;
        len
    }

    /// Remove and return the head extent, if any.
    ///
    /// # Safety
    ///
    /// The cache must have been initialized only with blocks in live mappings.
    pub(crate) unsafe fn pop_head(&mut self) -> Option<*mut u8> {
        let head = self.head;
        if head.is_null() {
            None
        } else {
            // SAFETY: `head` is linked in this list.
            unsafe { self.remove(head) };
            Some(head)
        }
    }

    /// Return the smallest cached extent (by mapping length), if any.
    ///
    /// Used to keep byte utilisation close to the retention budget when
    /// evicting an extent. The list is bounded by the 64 KiB budget and minimum
    /// 4 KiB extent, so this bounded scan is not on the allocation fast path.
    ///
    /// # Safety
    ///
    /// `self` must contain only live whole-extent free blocks.
    pub(crate) unsafe fn smallest(&self) -> Option<*mut u8> {
        let mut cursor = self.head;
        let mut best = ptr::null_mut();
        let mut best_len = usize::MAX;
        while !cursor.is_null() {
            // SAFETY: list nodes are live whole-extent free blocks.
            let header = unsafe { read_header(cursor) };
            let len = header.span_bytes();
            if len < best_len {
                best = cursor;
                best_len = len;
            }
            // SAFETY: list node has valid links.
            cursor = unsafe { read_links(cursor) }.next;
        }
        if best.is_null() { None } else { Some(best) }
    }
}

/// Number of bytes in a validated extent header, used by release paths.
#[cfg(test)]
pub(crate) fn extent_len(header: &BlockHeader) -> usize {
    (header.span_units as usize) << 4
}

/// Release a detached extent mapping through the source.
///
/// The caller must already have removed every metadata reference to `base`
/// before calling this function.
pub(crate) fn release_mapping(
    source: &mut dyn PageSource,
    base: *mut u8,
    len: usize,
) -> UnmapOutcome {
    source.release(base, len)
}

#[cfg(test)]
#[path = "extent_ut.rs"]
mod tests;
