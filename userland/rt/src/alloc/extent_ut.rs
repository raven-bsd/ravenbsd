// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use core::ptr;

use super::{EmptyList, UnmapOutcome, extent_len, init_extent, whole_extent_len};
use crate::alloc::block::{BlockHeader, read_header, read_links, write_header};

#[repr(C, align(4096))]
struct AlignedPage([u8; 4096]);

#[repr(C, align(4096))]
struct AlignedTwoPages([u8; 8192]);

#[test]
fn init_extent_creates_one_whole_free_block() {
    let mut page = AlignedPage([0; 4096]);
    let base = page.0.as_mut_ptr();
    // SAFETY: page is a live, writable, page-aligned mapping of 4096 bytes.
    let header = unsafe { init_extent(base, 4096) }.unwrap();
    assert!(header.is_free());
    assert!(header.is_whole_extent());
    assert_eq!(header.size_units(), 4096 / 16);
    assert_eq!(extent_len(&header), 4096);
    // SAFETY: init_extent just wrote the header.
    let read = unsafe { read_header(base) };
    assert_eq!(read, header);
    // SAFETY: base is a whole free extent block.
    assert_eq!(unsafe { whole_extent_len(base) }, Some(4096));
}

#[test]
fn init_extent_rejects_invalid_mappings() {
    let mut unaligned = [0u8; 8192];
    let pointer = unaligned.as_mut_ptr();
    // SAFETY: pointer is writable; validation must reject alignment/length.
    assert!(unsafe { init_extent(pointer, 4096) }.is_none());
    let mut page = AlignedPage([0; 4096]);
    let base = page.0.as_mut_ptr();
    // SAFETY: base is writable; non-page lengths and zero pointers are rejected.
    assert!(unsafe { init_extent(base, 2048) }.is_none());
    // SAFETY: null is explicitly rejected before any dereference.
    assert!(unsafe { init_extent(ptr::null_mut(), 4096) }.is_none());
}

#[test]
fn empty_list_tracks_links_bytes_and_count() {
    let mut one = AlignedPage([0; 4096]);
    let mut two = AlignedTwoPages([0; 8192]);
    let first = one.0.as_mut_ptr();
    let second = two.0.as_mut_ptr();
    let mut list = EmptyList::new();
    assert!(list.is_empty());
    assert_eq!(list.bytes(), 0);
    // SAFETY: both addresses are valid fresh extents.
    unsafe {
        init_extent(first, 4096);
        init_extent(second, 8192);
        assert_eq!(list.insert(first), Some(4096));
        assert_eq!(list.insert(second), Some(8192));
    }
    assert_eq!(list.count(), 2);
    assert_eq!(list.bytes(), 12 * 1024);
    assert_eq!(list.head(), second);
    // SAFETY: both extents are linked in the list.
    unsafe {
        let links_second = read_links(second);
        let links_first = read_links(first);
        assert_eq!(links_second.next, first);
        assert_eq!(links_second.prev, ptr::null_mut());
        assert_eq!(links_first.prev, second);
        assert_eq!(links_first.next, ptr::null_mut());
        assert_eq!(list.remove(first), 4096);
    }
    assert_eq!(list.count(), 1);
    assert_eq!(list.bytes(), 8192);
    // SAFETY: second remains on the list.
    unsafe {
        assert_eq!(list.pop_head(), Some(second));
    }
    assert!(list.is_empty());
    assert_eq!(list.bytes(), 0);
}

#[test]
fn empty_list_rejects_partial_free_blocks() {
    let mut buffer = AlignedPage([0; 4096]);
    let block = buffer.0.as_mut_ptr();
    let header = BlockHeader::new(128, 0, 0, 256, true);
    // SAFETY: block points to writable buffer storage.
    unsafe { write_header(block, header) };
    let mut list = EmptyList::new();
    // SAFETY: header is partial; insertion must be refused.
    assert!(unsafe { list.insert(block) }.is_none());
    assert!(list.is_empty());
}

#[test]
fn release_outcomes_are_distinct() {
    assert_ne!(UnmapOutcome::Released, UnmapOutcome::Failed);
    assert_ne!(UnmapOutcome::Failed, UnmapOutcome::Uncertain);
}
