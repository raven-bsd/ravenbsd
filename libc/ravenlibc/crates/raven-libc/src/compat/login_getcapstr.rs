// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login_getcapstr` C-ABI export (FreeBSD `lib/libutil/login_cap.c`).

use core::ffi::{c_char, c_void};

use raven_libc_compat::getcap::CgetError;

/// `login_getcapstr`.
///
/// # Safety
/// `capability` is NULL or NUL terminated; `class` is NULL or a handle from
/// `login_getclass`/`login_getpwclass`; `default`/`error` are NULL or NUL
/// terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login_getcapstr(
    class: *mut c_void,
    capability: *const c_char,
    default: *const c_char,
    error: *const c_char,
) -> *mut c_char {
    let fallback = default.cast_mut();
    if capability.is_null() {
        return fallback;
    }
    // SAFETY: the caller's NUL-terminated capability.
    let capability = unsafe { crate::ffi::cstr::slice(capability) };
    // SAFETY: the caller's class handle.
    let Some(class) = (unsafe { super::login_cap_state::class(class) }) else {
        return fallback;
    };
    match class.cap_string(capability) {
        Ok(value) => super::login_cap_state::capstr(&value),
        Err(CgetError::NotFound) => fallback,
        Err(_) => error.cast_mut(),
    }
}
