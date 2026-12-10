// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `getpassphrase(3)`: the BSD spelling of `getpass` that accepts a longer
//! passphrase. Raven's `getpass` already reads into a 128-byte buffer, so the
//! BSD entry point forwards to it (NetBSD `lib/libc/gen/getpass.c`).

use core::ffi::c_char;

/// `getpassphrase`.
///
/// # Safety
/// `prompt` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpassphrase(prompt: *const c_char) -> *mut c_char {
    // SAFETY: forwarded `getpass` contract.
    unsafe { super::getpass::getpass(prompt) }
}
