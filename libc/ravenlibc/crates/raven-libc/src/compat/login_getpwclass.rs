// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login_getpwclass` C-ABI export (FreeBSD `lib/libutil/login_cap.c`).

use core::ffi::c_void;

/// `login_getpwclass`.
///
/// # Safety
/// `passwd` is NULL or the caller's `struct passwd`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login_getpwclass(passwd: *const c_void) -> *mut c_void {
    // SAFETY: the caller's `struct passwd` or NULL.
    let name = unsafe { super::login_cap_state::pwclass_name(passwd) };
    match super::login_cap_state::load(&name) {
        Some(class) => super::login_cap_state::into_handle(class),
        None => core::ptr::null_mut(),
    }
}
