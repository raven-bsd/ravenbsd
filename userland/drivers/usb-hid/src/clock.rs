// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Monotonic clock access for the console input drivers.

use raven_abi::types::clock::MONOTONIC;

/// Read the monotonic clock in nanoseconds.
///
/// Returns zero when the syscall is unavailable; the keyboard service still delivers the initial
/// key press, while typematic repeat waits for a valid timestamp.
#[must_use]
pub fn monotonic_ns() -> u64 {
    raven_rt::clock_get(MONOTONIC).map_or(0, |time| {
        let seconds = u64::try_from(time.tv_sec).unwrap_or(0);
        let nanos = u64::try_from(time.tv_nsec).unwrap_or(0);
        seconds
            .saturating_mul(1_000_000_000)
            .saturating_add(nanos)
    })
}
