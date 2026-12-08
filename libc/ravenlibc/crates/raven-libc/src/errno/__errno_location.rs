// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `__errno_location(3)`.
use core::ffi::c_int;

/// The address of the calling thread's `errno` cell.
#[unsafe(no_mangle)]
pub extern "C" fn __errno_location() -> *mut c_int {
    // The static and shared libc expose the K25a `errno_location` alias with the same contract
    // (`raven-libc-personality-bsd::errno_alias`). Calling it here keeps that symbol in
    // `libc.so.1`, which a dynamically linked program selects for the crates.io `errno` crate.
    crate::platform::errno_location::errno_location()
}
