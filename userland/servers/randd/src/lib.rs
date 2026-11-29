// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure random-source bookkeeping for `randd`.
//!
//! The server re-seeds its ChaCha20 generator every 64 KiB from the monotonic clock. This is a
//! testable policy module; the actual clock read and the device handler live in the target
//! binary. The output is **not cryptographically secure** until a real entropy source exists.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use raven_prng::{Generator, seed_from_entropy};

/// Re-seed interval in bytes.
pub const RESEED_BYTES: usize = 64 * 1024;

/// A generator plus the clock-based re-seed policy.
pub struct Source {
    generator: Generator,
    salt: usize,
    since_reseed: usize,
}

impl Source {
    /// Seed from a clock value and a stack address.
    pub fn new(clock_ns: u64, stack_addr: usize) -> Self {
        Self {
            generator: Generator::from_entropy(clock_ns, stack_addr),
            salt: stack_addr,
            since_reseed: 0,
        }
    }

    /// Fill `out`; re-seeds first when the interval has elapsed.
    pub fn fill(&mut self, out: &mut [u8], clock_ns: u64) -> usize {
        if self.since_reseed >= RESEED_BYTES {
            self.generator
                .reseed(&seed_from_entropy(clock_ns, self.salt));
            self.since_reseed = 0;
        }
        self.generator.fill(out);
        self.since_reseed = self.since_reseed.saturating_add(out.len());
        out.len()
    }

    /// Mix written bytes into the generator state.
    pub fn mix(&mut self, input: &[u8]) {
        self.generator.mix(input);
    }

    /// Bytes produced since the last re-seed.
    pub fn bytes_since_reseed(&self) -> usize {
        self.since_reseed
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
