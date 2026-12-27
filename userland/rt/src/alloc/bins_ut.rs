// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{BIN_COUNT, Bins, bin_index, bin_lower_units, block_bytes};
use crate::alloc::block::read_links;

#[repr(C, align(16))]
struct AlignedBuffer([u8; 4096]);

#[test]
fn bin_index_matches_policy_a_partition() {
    assert_eq!(bin_index(2), 2);
    assert_eq!(bin_index(7), 7);
    assert_eq!(bin_index(8), 8);
    assert_eq!(bin_index(9), 8);
    assert_eq!(bin_index(10), 9);
    assert_eq!(bin_index(15), 11);
    assert_eq!(bin_index(16), 12);
    assert_eq!(bin_index(31), 15);
    assert_eq!(bin_index(32), 16);
    assert_eq!(bin_index(64), 20);
    assert_eq!(bin_index(4096), 44);
    assert_eq!(bin_index(8191), BIN_COUNT - 1);
    assert_eq!(bin_index(8192), BIN_COUNT - 1);
    assert_eq!(bin_index(1_000_000), BIN_COUNT - 1);
}

#[test]
fn bin_lower_bounds_are_monotonic() {
    let mut previous = 0;
    for bin in 2..BIN_COUNT {
        let lower = bin_lower_units(bin);
        assert!(
            lower >= previous,
            "bin {bin} lower bound {lower} < {previous}"
        );
        previous = lower;
    }
    for units in 2..=200_000_u32 {
        let bin = bin_index(units);
        assert!(bin_lower_units(bin) <= units, "units {units} bin {bin}");
    }
    assert_eq!(block_bytes(2), 32);
}

#[test]
fn insert_remove_is_lifo_and_updates_mask() {
    let mut buffer = AlignedBuffer([0; 4096]);
    let base = buffer.0.as_mut_ptr();
    let block_a = base;
    // SAFETY: 64/128 bytes stay inside the 4096-byte stack buffer.
    let block_b = unsafe { base.add(64) };
    // SAFETY: 128 bytes stay inside the 4096-byte stack buffer.
    let block_c = unsafe { base.add(128) };
    let mut bins = Bins::new();
    assert!(bins.is_empty());
    assert_eq!(bins.next_nonempty_bin(0), None);
    // SAFETY: blocks are non-overlapping live stack regions with link space.
    unsafe {
        bins.insert(block_a, 4);
        assert_eq!(bins.head(bin_index(4)), block_a);
        assert_eq!(bins.next_nonempty_bin(0), Some(bin_index(4)));
        bins.insert(block_b, 4);
        assert_eq!(bins.head(bin_index(4)), block_b);
        // SAFETY: both blocks are linked in the same bin.
        let links_b = read_links(block_b);
        let links_a = read_links(block_a);
        assert_eq!(links_b.next, block_a);
        assert_eq!(links_b.prev, core::ptr::null_mut());
        assert_eq!(links_a.prev, block_b);
        assert_eq!(links_a.next, core::ptr::null_mut());
        bins.insert(block_c, 9);
        assert_ne!(bins.mask() & (1u64 << bin_index(9)), 0);
        assert_eq!(bins.next_nonempty_bin(bin_index(9)), Some(bin_index(9)));
        bins.remove(block_a, 4);
        assert_eq!(bins.head(bin_index(4)), block_b);
        let links_b = read_links(block_b);
        assert_eq!(links_b.next, core::ptr::null_mut());
        assert_eq!(links_b.prev, core::ptr::null_mut());
        bins.remove(block_b, 4);
        assert_eq!(bins.head(bin_index(4)), core::ptr::null_mut());
        assert_eq!(bins.mask() & (1u64 << bin_index(4)), 0);
        bins.remove(block_c, 9);
        assert!(bins.is_empty());
    }
}

#[test]
fn remove_middle_preserves_neighbours_and_clear_resets() {
    let mut buffer = AlignedBuffer([0; 4096]);
    let base = buffer.0.as_mut_ptr();
    let a = base;
    // SAFETY: 64 bytes stay inside the 4096-byte stack buffer.
    let b = unsafe { base.add(64) };
    // SAFETY: 128 bytes stay inside the 4096-byte stack buffer.
    let c = unsafe { base.add(128) };
    let mut bins = Bins::new();
    // SAFETY: three live non-overlapping blocks in the stack buffer.
    unsafe {
        bins.insert(a, 5);
        bins.insert(b, 5);
        bins.insert(c, 5);
        bins.remove(b, 5);
        let links_c = read_links(c);
        let links_a = read_links(a);
        assert_eq!(links_c.next, a);
        assert_eq!(links_a.prev, c);
        assert_eq!(bins.head(bin_index(5)), c);
        bins.clear();
        assert!(bins.is_empty());
        assert_eq!(bins.head(bin_index(5)), core::ptr::null_mut());
    }
}
