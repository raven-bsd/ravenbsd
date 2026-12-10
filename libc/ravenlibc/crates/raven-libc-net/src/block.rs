// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Client-side blocking deadlines.

use raven_libc_platform::backend::SysBackend;

use crate::NetEnv;

/// Read the kernel monotonic clock in milliseconds for the network seams.
///
/// `CLOCK_GET` accepts the kernel wire id ([`raven_libc_sys::sys::WIRE_CLOCK_MONOTONIC`]),
/// not the public C ABI `CLOCK_MONOTONIC` value (4). Passing the public value returned
/// `EINVAL`, so this adapter read zero and a deadline never counted down across a
/// readiness retry. A failed read still returns zero; the caller waits on readiness.
pub fn monotonic_ms<B: SysBackend>(backend: &B) -> u64 {
    match backend.clock_get(raven_libc_abi::time::CLOCK_MONOTONIC as u32) {
        Ok(time) => u64::try_from(time.tv_sec)
            .unwrap_or(0)
            .saturating_mul(1000)
            .saturating_add(u64::try_from(time.tv_nsec).unwrap_or(0) / 1_000_000),
        Err(_) => 0,
    }
}

/// A monotonic deadline; `None` means "wait forever".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadline {
    end: Option<u64>,
}

impl Deadline {
    /// Build a deadline from an optional millisecond timeout.
    #[must_use]
    pub fn new(env: &dyn NetEnv, timeout_ms: Option<u64>) -> Self {
        Self {
            end: timeout_ms.map(|timeout| env.monotonic_ms().saturating_add(timeout)),
        }
    }

    /// The remaining milliseconds, or `None` for an infinite deadline.
    #[must_use]
    pub fn remaining(&self, env: &dyn NetEnv) -> Option<u64> {
        self.end.map(|end| end.saturating_sub(env.monotonic_ms()))
    }

    /// Whether the deadline has passed.
    #[must_use]
    pub fn expired(&self, env: &dyn NetEnv) -> bool {
        self.end.is_some_and(|end| env.monotonic_ms() >= end)
    }

    /// The absolute end, for tests.
    #[must_use]
    pub const fn end(&self) -> Option<u64> {
        self.end
    }
}

#[cfg(test)]
#[path = "block_ut.rs"]
mod tests;
