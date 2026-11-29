// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

//! The shell guard storage: a word-wide store and read.

use super::*;

#[test]
fn the_stack_overflow_message_is_the_donor_text() {
    assert_eq!(
        STACK_OVERFLOW_MESSAGE,
        b"stack overflow detected; terminated"
    );
}

#[test]
fn the_guard_round_trips_a_word() {
    set(0x5a5a_5a5a_5a5a_5a5a);
    assert_eq!(get(), 0x5a5a_5a5a_5a5a_5a5a);
    set(0);
    assert_eq!(get(), 0);
}
