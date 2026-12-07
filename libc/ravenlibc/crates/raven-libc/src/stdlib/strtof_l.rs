// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `strtof_l`: the C-locale `strtof`; the locale handle is accepted and ignored.

use core::ffi::{c_char, c_void};

/// Parse a float in the C locale.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtof_l(
    s: *const c_char,
    endptr: *mut *mut c_char,
    _locale: *mut c_void,
) -> f32 {
    // SAFETY: the caller's `strtof` contract.
    unsafe { crate::stdlib::strtof::strtof_c(s, endptr) }
}
