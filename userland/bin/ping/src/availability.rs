// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! Bounded acquisition of the asynchronously started network service.
//!
//! Like VFS's scheme-readiness wait, only an absent provider is retryable.
//! Permission, transport and protocol failures retain their original meaning.
//! Acquisition shares the ping deadline; it never grants a fresh probe budget.

use raven_proto_net::Errno;

const RETRY_MS: u64 = 10;

/// Real endpoint/clock operations, also exercised by deterministic host controls.
pub trait Endpoint {
    /// One acquired connection.
    type Connection;
    /// Open the validated network endpoint.
    fn open(&mut self) -> Result<Self::Connection, Errno>;
    /// Read monotonic milliseconds.
    fn now_ms(&mut self) -> Result<u64, Errno>;
    /// Yield while an optional provider starts.
    fn wait_ms(&mut self, milliseconds: u64) -> Result<(), Errno>;
}

/// Await an absent provider without retrying real endpoint failures.
///
/// The attempt bound is independent of clock progress, so a stopped clock or
/// repeated interrupted sleeps cannot turn the wait into an infinite loop.
/// A live server's OPEN retains the existing scheme-IPC semantics.
pub fn acquire<E: Endpoint>(
    endpoint: &mut E,
    started_ms: u64,
    deadline_ms: u64,
) -> Result<E::Connection, Errno> {
    let budget = deadline_ms.checked_sub(started_ms).ok_or(Errno::EINVAL)?;
    if budget > crate::MAX_TIMEOUT_SECS * 1000 {
        return Err(Errno::EINVAL);
    }
    let mut previous = started_ms;
    for _ in 0..=budget.div_ceil(RETRY_MS) {
        let now = endpoint.now_ms()?;
        if now < previous {
            return Err(Errno::EIO);
        }
        if now >= deadline_ms {
            return Err(Errno::ETIMEDOUT);
        }
        previous = now;
        match endpoint.open() {
            Ok(connection) => return Ok(connection),
            Err(Errno::ENOENT) => {}
            Err(error) => return Err(error),
        }
        match endpoint.wait_ms(RETRY_MS.min(deadline_ms - now)) {
            Ok(()) | Err(Errno::EINTR) => {}
            Err(error) => return Err(error),
        }
    }
    Err(Errno::ETIMEDOUT)
}

#[cfg(test)]
#[path = "availability_ut.rs"]
mod tests;
