// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login_getcapbool` C-ABI export (FreeBSD `lib/libutil/login_cap.c`).

use core::ffi::{c_char, c_int, c_void};

/// `login_getcapbool`.
///
/// # Safety
/// `capability` is NULL or NUL terminated; `class` is NULL or a handle from
/// `login_getclass`/`login_getpwclass`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login_getcapbool(
    class: *mut c_void,
    capability: *const c_char,
    default: c_int,
) -> c_int {
    if capability.is_null() {
        return default;
    }
    // SAFETY: the caller's NUL-terminated capability.
    let capability = unsafe { crate::ffi::cstr::slice(capability) };
    // SAFETY: the caller's class handle.
    let class = unsafe { super::login_cap_state::class(class) };
    raven_libc_compat::login_cap::login_getcapbool(class, capability, default)
}
