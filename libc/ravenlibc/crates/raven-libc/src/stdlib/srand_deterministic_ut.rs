// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `srand_deterministic` seeds the seeded `rand()` generator (OpenBSD `rand.c`).

#![allow(clippy::unwrap_used, clippy::panic)]

use super::*;

#[test]
fn the_seeded_sequence_is_reproducible() {
    crate::stdlib::srand::srand(1);
    let expected = crate::stdlib::rand::rand();
    crate::stdlib::srand::srand(1);
    srand_deterministic(1);
    let actual = crate::stdlib::rand::rand();
    assert_eq!(actual, expected);
    // The NetBSD `random.c` TYPE_3 seed-1 first value (the `rand_ut` donor vector).
    assert_eq!(actual, 1_804_289_383);
}
