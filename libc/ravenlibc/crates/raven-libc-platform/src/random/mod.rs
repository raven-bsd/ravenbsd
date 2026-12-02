// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Entropy for ravenlibc.
//!
//! The kernel `GETRANDOM` is the only cryptographic seed. `getrandom` and `getentropy` fail
//! closed on `ENOSYS`/`EAGAIN`/a short read; there is no `rand:`, clock, stack or userspace
//! fallback. `ENTROPY_WEAK` stays set until a full kernel read succeeds.

pub mod getentropy;

pub use getentropy::{
    GETENTROPY_MAX, KernelRandom, RealKernel, cached_handle, entropy_weak, getentropy, getrandom,
    mark_strong, read_rand, seed,
};

#[cfg(test)]
#[path = "random_ut.rs"]
mod tests;
