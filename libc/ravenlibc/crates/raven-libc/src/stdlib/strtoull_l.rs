// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `strtoull_l`: the C-locale `strtoull`; the locale handle is accepted and ignored.

use core::ffi::{c_char, c_int, c_void};

/// Parse an unsigned long long in the C locale.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoull_l(
    s: *const c_char,
    endptr: *mut *mut c_char,
    base: c_int,
    _locale: *mut c_void,
) -> u64 {
    // SAFETY: the caller's `strtoull` contract.
    unsafe { crate::stdlib::strtoul::strtoull(s, endptr, base) }
}
