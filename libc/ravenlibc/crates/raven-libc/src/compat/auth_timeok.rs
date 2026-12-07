// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `auth_timeok` C-ABI export (FreeBSD `lib/libutil/login_ok.c`).

use core::ffi::{c_int, c_void};

/// `auth_timeok`.
///
/// # Safety
/// `class` is NULL or a handle from `login_getclass`/`login_getpwclass`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn auth_timeok(class: *mut c_void, when: i64) -> c_int {
    // SAFETY: the caller's class handle.
    match unsafe { super::login_cap_state::class(class) } {
        Some(class) => c_int::from(class.auth_timeok(when)),
        None => super::login_cap_state::ALLOW,
    }
}
