// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `_Fork(2)`: process construction and child repair without the atfork handlers.
use core::ffi::c_int;

/// The C23 raw fork; it returns like [`crate::process::fork::fork`] and does not run application
/// prepare/parent/child handlers.
#[unsafe(no_mangle)]
pub extern "C" fn _Fork() -> c_int {
    crate::process::fork::fork_raw()
}
