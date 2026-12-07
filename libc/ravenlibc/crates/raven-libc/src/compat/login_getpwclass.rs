// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login_getpwclass` C-ABI export.

use core::ffi::c_void;

/// `login_getpwclass`.
///
/// # Safety
/// `passwd` is NULL or the caller's `struct passwd`; it is not read because the
/// login.conf database is absent.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login_getpwclass(passwd: *const c_void) -> *mut c_void {
    raven_libc_compat::login_cap::login_getpwclass(!passwd.is_null())
}
