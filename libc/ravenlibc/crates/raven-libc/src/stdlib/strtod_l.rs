// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `strtod_l`: the C-locale `strtod`; the locale handle is accepted and ignored.
//!
//! Raven has one numeric locale: the C locale used by `atof`/`strtod` and the dtoa crate.
//! The `_l` form therefore parses with the same C data, exactly as `strcoll_l` accepts and
//! ignores its handle. A locale-aware numeric conversion is a later locale batch.

use core::ffi::{c_char, c_void};

/// Parse a double in the C locale.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtod_l(
    s: *const c_char,
    endptr: *mut *mut c_char,
    _locale: *mut c_void,
) -> f64 {
    // SAFETY: the caller's `strtod` contract.
    unsafe { crate::stdlib::atof::strtod_c(s, endptr) }
}
