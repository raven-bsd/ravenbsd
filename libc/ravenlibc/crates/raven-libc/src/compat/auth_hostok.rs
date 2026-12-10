// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `auth_hostok` C-ABI export (FreeBSD `lib/libutil/login_ok.c`).

use core::ffi::{c_char, c_int, c_void};

/// `auth_hostok`.
///
/// # Safety
/// `host` and `ip` are NULL or NUL terminated; `class` is NULL or a handle
/// from `login_getclass`/`login_getpwclass`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn auth_hostok(
    class: *mut c_void,
    host: *const c_char,
    ip: *const c_char,
) -> c_int {
    let host = if host.is_null() {
        &[][..]
    } else {
        // SAFETY: the caller's NUL-terminated host.
        unsafe { crate::ffi::cstr::slice(host) }
    };
    let ip = if ip.is_null() {
        &[][..]
    } else {
        // SAFETY: the caller's NUL-terminated address.
        unsafe { crate::ffi::cstr::slice(ip) }
    };
    // SAFETY: the caller's class handle.
    match unsafe { super::login_cap_state::class(class) } {
        Some(class) => c_int::from(class.auth_hostok(host, ip)),
        None => super::login_cap_state::ALLOW,
    }
}
