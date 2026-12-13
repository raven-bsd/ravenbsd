// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `srand_deterministic(3)`: make `rand()` reproducible from a seed.
// RavenBSD: transpiled from openbsd:lib/libc/stdlib/rand.c @ 4ce71f2817f675745b0596aaf04de4a122b1cc52
//!
//! Transpiled from OpenBSD `lib/libc/stdlib/rand.c`
//! (`openbsd=4ce71f2817f675745b0596aaf04de4a122b1cc52`). OpenBSD keeps a
//! deterministic-mode flag because its `rand()` is `arc4random()` unless the
//! deterministic seed is selected. Raven's `rand()` is already the seeded
//! generator (the process `DefaultRandom`), so the deterministic entry point
//! seeds that generator exactly as `srand(seed)` does; the observable
//! contract, a reproducible sequence from the seed, is the same.

use core::ffi::c_uint;

/// Seed the deterministic generator.
#[unsafe(no_mangle)]
pub extern "C" fn srand_deterministic(seed: c_uint) {
    crate::stdlib::srand::srand(seed);
}

#[cfg(test)]
#[path = "srand_deterministic_ut.rs"]
mod tests;
