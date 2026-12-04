// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `gettid`: the calling thread's stable id.
//!
//! The platform's `gettid` reads the Raven `THREAD_SELF` primitive; this member
//! is the C ABI. The errno mapping is the same `-1`/`errno` contract as the
//! other integer exports.

use core::ffi::c_int;

/// Map the platform result to the C return.
pub(crate) fn result(value: Result<c_int, raven_libc_platform::Errno>) -> c_int {
    crate::ffi::ret::platform_int(value)
}

/// The calling thread's stable tid.
///
/// # Safety
/// C ABI no arguments.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn gettid() -> c_int {
    result(crate::ffi::platform::global().gettid())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "gettid_ut.rs"]
mod tests;
