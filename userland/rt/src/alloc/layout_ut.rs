// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use core::alloc::Layout;

use super::{
    BLOCK_HEADER, EMPTY_RETENTION_BUDGET, INITIAL_EXTENT, LARGE, MAX_ADAPTIVE_EXTENT,
    MAX_BLOCK_UNITS, MIN_BLOCK, MIN_BLOCK_UNITS, PAGE_SIZE, bytes_to_units, dedicated_len,
    effective_align, fresh_alignment_slack, is_dedicated, minimum_extent_len, mixed_block_units,
    prefix_for_placement, round_up, units_to_bytes, validate_extent_len,
};

#[test]
fn round_up_checks_overflow() {
    assert_eq!(round_up(1, 16), Some(16));
    assert_eq!(round_up(16, 16), Some(16));
    assert_eq!(round_up(4096, 4096), Some(4096));
    assert_eq!(round_up(usize::MAX, 16), None);
    assert_eq!(round_up(usize::MAX - 14, 16), None);
    assert_eq!(round_up(usize::MAX - 15, 16), Some(usize::MAX - 15));
}

#[test]
fn unit_conversions_are_exact_and_bounded() {
    assert_eq!(units_to_bytes(2), 32);
    assert_eq!(bytes_to_units(32), Some(2));
    assert_eq!(bytes_to_units(33), None);
    assert_eq!(bytes_to_units(usize::MAX), None);
    assert_eq!(
        bytes_to_units(units_to_bytes(MAX_BLOCK_UNITS)),
        Some(MAX_BLOCK_UNITS)
    );
}

#[test]
fn dedicated_threshold_matches_original_routing() {
    let mixed = Layout::from_size_align(65535, 16).unwrap();
    let dedicated = Layout::from_size_align(65536, 16).unwrap();
    let over_aligned = Layout::from_size_align(65536, 8192).unwrap();
    assert!(!is_dedicated(mixed));
    assert_eq!(dedicated_len(dedicated), Some(LARGE));
    assert!(is_dedicated(dedicated));
    assert!(!is_dedicated(over_aligned));
}

#[test]
fn zero_size_layout_rounds_to_minimum_block_internally() {
    let zero = Layout::from_size_align(0, 1).unwrap();
    assert_eq!(mixed_block_units(zero), Some(MIN_BLOCK_UNITS));
    assert_eq!(minimum_extent_len(zero), Some(PAGE_SIZE));
}

#[test]
fn unrepresentable_refill_extents_are_rejected() {
    let huge_align = Layout::from_size_align(1, 1usize << 35).unwrap();
    assert_eq!(minimum_extent_len(huge_align), None);
    assert_eq!(
        minimum_extent_len(Layout::from_size_align(1, 1usize << 34).unwrap()),
        Some((1usize << 34) + PAGE_SIZE)
    );
}

#[test]
fn mixed_blocks_include_one_header_and_round_to_16() {
    assert_eq!(
        mixed_block_units(Layout::from_size_align(0, 1).unwrap()),
        Some(2)
    );
    assert_eq!(
        mixed_block_units(Layout::from_size_align(16, 16).unwrap()),
        Some(2)
    );
    assert_eq!(
        mixed_block_units(Layout::from_size_align(17, 16).unwrap()),
        Some(3)
    );
    assert_eq!(
        mixed_block_units(Layout::from_size_align(4080, 16).unwrap()),
        Some(4096 / 16)
    );
    assert_eq!(
        mixed_block_units(Layout::from_size_align(4096, 16).unwrap()),
        Some(4112 / 16)
    );
    let max_layout = Layout::from_size_align(isize::MAX as usize - 15, 16).unwrap();
    assert_eq!(mixed_block_units(max_layout), None);
}

#[test]
fn placement_slack_accounts_for_the_header() {
    for (align, slack) in [
        (1, 0),
        (16, 0),
        (32, 48),
        (64, 48),
        (256, 240),
        (4096, 4080),
    ] {
        let layout = Layout::from_size_align(1, align).unwrap();
        assert_eq!(effective_align(layout), align.max(16));
        assert_eq!(fresh_alignment_slack(align.max(16)), Some(slack));
    }
    assert_eq!(fresh_alignment_slack(8192), Some(8176));
}

#[test]
fn prefix_placement_matches_alignment_and_minimum_fragment() {
    // Align 64, block offset 32: payload address offset 48; next aligned payload
    // is at offset 128, so the header starts at 112 and the prefix is 80 bytes.
    assert_eq!(prefix_for_placement(32, 64), Some(80));
    // Align 32 at offset 0: payload 16 is misaligned; minimal header offset 16
    // leaves only a 16-byte unrepresentable prefix, so placement advances by 32.
    assert_eq!(prefix_for_placement(0, 32), Some(48));
    assert_eq!(prefix_for_placement(0, 16), Some(0));
    assert_eq!(prefix_for_placement(0, 64), Some(48));
}

#[test]
fn minimum_extent_lengths_cover_header_and_alignment_slack() {
    let one = Layout::from_size_align(1, 1).unwrap();
    assert_eq!(minimum_extent_len(one), Some(INITIAL_EXTENT));
    let page_payload = Layout::from_size_align(4096, 16).unwrap();
    assert_eq!(minimum_extent_len(page_payload), Some(2 * PAGE_SIZE));
    let big = Layout::from_size_align(65535, 16).unwrap();
    assert_eq!(minimum_extent_len(big), Some(17 * PAGE_SIZE));
    let aligned = Layout::from_size_align(1, 4096).unwrap();
    assert_eq!(minimum_extent_len(aligned), Some(2 * PAGE_SIZE));
    let exceptional = Layout::from_size_align(65536, 8192).unwrap();
    assert_eq!(minimum_extent_len(exceptional), Some(18 * PAGE_SIZE));
    assert_eq!(
        minimum_extent_len(Layout::from_size_align(isize::MAX as usize - 15, 16).unwrap()),
        None
    );
}

#[test]
fn extent_length_validation_pages_and_limits() {
    assert_eq!(validate_extent_len(1), Some(PAGE_SIZE));
    assert_eq!(validate_extent_len(PAGE_SIZE), Some(PAGE_SIZE));
    assert_eq!(validate_extent_len(PAGE_SIZE + 1), Some(2 * PAGE_SIZE));
    assert_eq!(validate_extent_len(usize::MAX), None);
    assert_eq!(validate_extent_len(ADAPTIVE_CAP), Some(MAX_ADAPTIVE_EXTENT));
}

const ADAPTIVE_CAP: usize = MAX_ADAPTIVE_EXTENT;
const _: () = assert!(MIN_BLOCK == BLOCK_HEADER + 16);
const _: () = assert!(EMPTY_RETENTION_BUDGET == 64 * 1024);
