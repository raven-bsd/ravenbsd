// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login_getcapnum` C-ABI export (FreeBSD `lib/libutil/login_cap.c`).

use core::ffi::{c_char, c_void};

use raven_libc_compat::getcap::CgetError;

/// `login_getcapnum`.
///
/// # Safety
/// `capability` is NULL or NUL terminated; `class` is NULL or a handle from
/// `login_getclass`/`login_getpwclass`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login_getcapnum(
    class: *mut c_void,
    capability: *const c_char,
    default: u64,
    error: u64,
) -> u64 {
    if capability.is_null() {
        return default;
    }
    // SAFETY: the caller's NUL-terminated capability.
    let capability = unsafe { crate::ffi::cstr::slice(capability) };
    // SAFETY: the caller's class handle.
    let Some(class) = (unsafe { super::login_cap_state::class(class) }) else {
        return default;
    };
    match class.cap_number(capability) {
        Ok(value) => value as u64,
        Err(CgetError::NotFound) => default,
        Err(_) => error,
    }
}
