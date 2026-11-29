// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `arc4random_buf` strong-entropy gate tests.
//!
//! The fatal `no_entropy` exit is in `raven-libc-rand`; these tests prove the shell only
//! reports a strong fill when the platform read succeeded **and** the source is not weak.

use super::{strong_entropy, uniform_from};

#[test]
fn a_successful_strong_read_is_accepted() {
    assert!(strong_entropy(true, false));
}

#[test]
fn a_weak_source_is_rejected_even_when_the_read_succeeded() {
    assert!(!strong_entropy(true, true));
}

#[test]
fn a_failed_read_is_rejected() {
    assert!(!strong_entropy(false, false));
    assert!(!strong_entropy(false, true));
}

#[test]
fn the_no_weak_fallback_rule_is_a_conjunction() {
    for read_ok in [false, true] {
        for weak in [false, true] {
            assert_eq!(strong_entropy(read_ok, weak), read_ok && !weak);
        }
    }
}

#[test]
fn uniform_below_two_returns_zero_without_a_draw() {
    let mut calls = 0u32;
    let mut next = || {
        calls += 1;
        7
    };
    assert_eq!(uniform_from(0, &mut next), 0);
    assert_eq!(uniform_from(1, &mut next), 0);
    assert_eq!(calls, 0);
}

#[test]
fn uniform_two_accepts_both_values() {
    let mut script = [0u32, 1].into_iter();
    let mut next = || script.next().unwrap_or(0);
    assert_eq!(uniform_from(2, &mut next), 0);
    assert_eq!(uniform_from(2, &mut next), 1);
}

#[test]
fn uniform_power_of_two_accepts_its_full_range() {
    let mut script = [0u32, 3].into_iter();
    let mut next = || script.next().unwrap_or(0);
    assert_eq!(uniform_from(4, &mut next), 0);
    assert_eq!(uniform_from(4, &mut next), 3);
}

#[test]
fn uniform_rejects_values_below_the_modulo_boundary() {
    let mut calls = 0u32;
    let mut script = [0u32, 4].into_iter();
    let mut next = || {
        calls += 1;
        script.next().unwrap_or(4)
    };
    assert_eq!(uniform_from(62, &mut next), 4);
    assert_eq!(calls, 2);
}

#[test]
fn uniform_full_range_rejects_zero() {
    let mut calls = 0u32;
    let mut script = [0u32, 1].into_iter();
    let mut next = || {
        calls += 1;
        script.next().unwrap_or(1)
    };
    assert_eq!(uniform_from(u32::MAX, &mut next), 1);
    assert_eq!(calls, 2);
}
