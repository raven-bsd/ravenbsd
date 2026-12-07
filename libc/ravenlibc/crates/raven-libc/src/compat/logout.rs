// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `logout` C-ABI export over the empty utmp database.

use core::ffi::{c_char, c_int};

/// `logout`.
///
/// # Safety
/// `line` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn logout(line: *const c_char) -> c_int {
    if line.is_null() {
        return raven_libc_compat::utmpx::logout(&[]);
    }
    // SAFETY: the caller's NUL-terminated line.
    let line = unsafe { crate::ffi::cstr::slice(line) };
    raven_libc_compat::utmpx::logout(line)
}
