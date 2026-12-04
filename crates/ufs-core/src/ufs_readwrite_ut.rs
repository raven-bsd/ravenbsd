// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the bounded read-ahead window.

use super::*;

#[test]
fn forward_request_prefetches_the_extent_up_to_the_window() {
    assert_eq!(readahead_blocks(15, 100), 4);
    assert_eq!(readahead_blocks(100, 1000), 4);
}

#[test]
fn window_stops_at_the_extent_boundary() {
    assert_eq!(readahead_blocks(0, 100), 1);
    assert_eq!(readahead_blocks(1, 100), 2);
}

#[test]
fn window_stops_at_eof() {
    assert_eq!(readahead_blocks(15, 0), 0);
    assert_eq!(readahead_blocks(15, 1), 1);
    assert_eq!(readahead_blocks(15, 3), 3);
}

#[test]
fn run_fragment_arithmetic_is_checked() {
    assert_eq!(run_frag(100, 8, 0).expect("first"), 100);
    assert_eq!(run_frag(100, 8, 3).expect("third"), 124);
    assert_eq!(run_frag(u64::MAX, 8, 1), Err(UfsError::Invalid));
}
