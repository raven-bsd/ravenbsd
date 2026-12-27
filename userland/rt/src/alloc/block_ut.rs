// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use core::ptr;

use super::{
    BlockHeader, FREE_BIT, FreeLinks, aligned_block_offset, extent_base, next_block, payload_ptr,
    prev_block, read_header, read_links, same_extent, write_header, write_links,
};
use crate::alloc::layout::MIN_BLOCK;

#[repr(C, align(16))]
struct AlignedBuffer([u8; 4096]);

#[test]
fn header_encodes_size_free_flag_and_boundaries() {
    let mut header = BlockHeader::new(4, 0, 0, 16, false);
    assert_eq!(header.size_units(), 4);
    assert_eq!(header.size_bytes(), 64);
    assert!(!header.is_free());
    assert!(header.is_valid());
    header.set_free(true);
    assert!(header.is_free());
    assert_eq!(header.size_units(), 4);
    assert_eq!(header.size_flags & FREE_BIT, FREE_BIT);
    header.set_size_units(5);
    assert!(header.is_free());
    assert_eq!(header.size_units(), 5);
    assert_eq!(header.end_units(), Some(5));
    assert!(!header.is_last());
    let whole = BlockHeader::new(8, 0, 0, 8, true);
    assert!(whole.is_whole_extent());
    assert!(whole.is_last());
}

#[test]
fn header_and_links_round_trip_in_memory() {
    let mut buffer = AlignedBuffer([0; 4096]);
    let block = buffer.0.as_mut_ptr();
    let header = BlockHeader::new(4, 0, 0, 16, false);
    // SAFETY: `block` is a live, 16-byte aligned stack buffer.
    unsafe { write_header(block, header) };
    // SAFETY: the header was just initialized at `block`.
    let read = unsafe { read_header(block) };
    assert_eq!(read, header);
    let other = buffer.0.as_mut_ptr();
    let links = FreeLinks {
        prev: ptr::null_mut(),
        next: other,
    };
    // SAFETY: a 64-byte block has room for its header and links.
    unsafe { write_links(block, links) };
    // SAFETY: links were just written for this free block.
    let read_links_value = unsafe { read_links(block) };
    assert_eq!(read_links_value, links);
    // SAFETY: block header is live.
    let payload = unsafe { payload_ptr(block) };
    assert_eq!(payload as usize, block as usize + 16);
}

#[test]
fn next_and_previous_block_stay_within_extent() {
    let mut buffer = AlignedBuffer([0; 4096]);
    let base = buffer.0.as_mut_ptr();
    let first = BlockHeader::new(4, 0, 0, 8, false);
    let second = BlockHeader::new(4, 4, 4, 8, false);
    // SAFETY: both blocks lie inside the 4096-byte test buffer.
    let second_block = unsafe { base.add(64) };
    // SAFETY: headers describe adjacent blocks inside the stack buffer.
    assert_eq!(unsafe { next_block(base, &first) }, Some(second_block));
    // SAFETY: second is the last block of the synthetic extent.
    assert_eq!(unsafe { next_block(second_block, &second) }, None);
    // SAFETY: first has prev_units zero (extent start).
    assert_eq!(unsafe { prev_block(base, &first) }, None);
    // SAFETY: second's prev_units points to the first block in the buffer.
    assert_eq!(unsafe { prev_block(second_block, &second) }, Some(base));
    // SAFETY: offset metadata points back to `base` inside the buffer.
    assert_eq!(unsafe { extent_base(second_block, &second) }, base);
}

#[test]
fn adjacent_separate_mappings_do_not_share_an_extent() {
    let mut left = AlignedBuffer([0; 4096]);
    let mut right = AlignedBuffer([0; 4096]);
    let left_base = left.0.as_mut_ptr();
    let right_base = right.0.as_mut_ptr();
    let left_header = BlockHeader::new(256, 0, 0, 256, true);
    let right_header = BlockHeader::new(256, 0, 0, 256, true);
    assert!(!same_extent(
        left_base,
        &left_header,
        right_base,
        &right_header
    ));
    // Even a forged adjacent offset from another header span is rejected by
    // the extent-base equality check.
    let left_split = BlockHeader::new(128, 0, 0, 256, true);
    let left_tail = BlockHeader::new(128, 128, 128, 256, true);
    // SAFETY: both blocks are inside the same 4096-byte mapping.
    let tail = unsafe { left_base.add(128 * 16) };
    assert!(same_extent(left_base, &left_split, tail, &left_tail));
    assert!(!same_extent(left_base, &left_split, right_base, &left_tail));
}

#[test]
fn aligned_block_offset_leaves_representable_prefix() {
    // For a 16-aligned base, align 64, payload alignment forces a 48-byte prefix.
    assert_eq!(aligned_block_offset(0x1000, 64), Some((48, 0x1030)));
    // Align 32 needs a 48-byte prefix rather than an unrepresentable 16.
    assert_eq!(aligned_block_offset(0x1000, 32), Some((48, 0x1030)));
    // Already 16-aligned payload needs no prefix.
    assert_eq!(aligned_block_offset(0x1000, 16), Some((0, 0x1000)));
    // Interior block at +32 with align 64 places payload at +128 (prefix 80).
    assert_eq!(aligned_block_offset(0x1020, 64), Some((80, 0x1070)));
    assert_eq!(MIN_BLOCK, 32);
}
