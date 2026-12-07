// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login_getclass` C-ABI export (FreeBSD `lib/libutil/login_cap.c`).

use core::ffi::{c_char, c_void};

/// `login_getclass`.
///
/// # Safety
/// `name` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login_getclass(name: *const c_char) -> *mut c_void {
    let class = if name.is_null() {
        &[][..]
    } else {
        // SAFETY: the caller's NUL-terminated class name.
        unsafe { crate::ffi::cstr::slice(name) }
    };
    match super::login_cap_state::load(class) {
        Some(class) => super::login_cap_state::into_handle(class),
        None => core::ptr::null_mut(),
    }
}
