// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure policy for the standard descriptors of a service child.

extern crate alloc;

use alloc::vec::Vec;

/// Build the standard descriptor map for a service child.
///
/// Fds 0 and 1 are the null device; fd 2 is the service's readiness/log file when it has one,
/// otherwise the null device too. `log.or(null)` keeps the stderr slot present when the log
/// open failed, so a daemon never starts without a standard error descriptor.
pub fn service_fdmap(null: Option<u32>, log: Option<u32>) -> Vec<(i32, u32)> {
    let mut fdmap = Vec::new();
    if let Some(handle) = null {
        fdmap.push((0, handle));
        fdmap.push((1, handle));
    }
    if let Some(handle) = log.or(null) {
        fdmap.push((2, handle));
    }
    fdmap
}

#[cfg(test)]
#[path = "service_ut.rs"]
mod tests;
