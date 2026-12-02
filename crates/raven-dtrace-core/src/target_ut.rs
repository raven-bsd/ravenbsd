// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the per-process trace target.

use super::*;

#[test]
fn the_empty_target_traces_everything() {
    let target = Target::NONE;
    assert!(!target.is_set());
    assert!(target.matches(1, 1));
    assert!(target.matches(u32::MAX, 0));
}

#[test]
fn a_pid_target_matches_only_that_process() {
    let target = Target::new(42, 0);
    assert!(target.is_set());
    assert!(target.matches(42, 7));
    assert!(target.matches(42, 8));
    assert!(!target.matches(41, 7));
    assert!(!target.matches(43, 8));
}

#[test]
fn a_tid_target_matches_only_that_thread() {
    let target = Target::new(0, 7);
    assert!(target.is_set());
    assert!(target.matches(1, 7));
    assert!(!target.matches(1, 8));
}

#[test]
fn a_combined_target_needs_both_fields() {
    let target = Target::new(42, 7);
    assert!(target.matches(42, 7));
    assert!(!target.matches(42, 8));
    assert!(!target.matches(41, 7));
}

#[test]
fn following_matches_a_direct_child() {
    let target = Target::following(42, 0);
    assert!(target.matches_record(42, 7, 1));
    assert!(target.matches_record(50, 7, 42));
    assert!(!target.matches_record(50, 7, 41));
    assert!(!target.matches_record(50, 7, 0));
}

#[test]
fn following_without_a_pid_is_the_wildcard() {
    let target = Target::following(0, 0);
    assert!(target.matches_record(50, 7, 0));
    assert!(target.matches_record(50, 7, 42));
}

#[test]
fn the_packed_word_is_never_confused_with_the_empty_target() {
    assert_eq!(Target::NONE.encode(), 0);
    assert_ne!(Target::new(1, 0).encode(), 0);
    assert_ne!(Target::new(0, 1).encode(), 0);
}

#[test]
fn encode_and_decode_round_trip() {
    for target in [
        Target::NONE,
        Target::new(1, 0),
        Target::new(0, 2),
        Target::new(0xdead_beef, 0xfeed_face),
    ] {
        assert_eq!(Target::decode(target.encode()), target);
    }
}
