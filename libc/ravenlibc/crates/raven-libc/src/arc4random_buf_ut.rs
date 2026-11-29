// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `arc4random_buf` strong-entropy gate tests.
//!
//! The fatal `no_entropy` exit is in `raven-libc-rand`; these tests prove the shell only
//! reports a strong fill when the platform read succeeded **and** the source is not weak.

use super::strong_entropy;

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
