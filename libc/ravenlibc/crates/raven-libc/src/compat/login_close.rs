// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login_close` C-ABI export (FreeBSD `lib/libutil/login_cap.c`).

use core::ffi::c_void;

/// `login_close`.
///
/// # Safety
/// `class` is NULL or a handle from `login_getclass`/`login_getpwclass` that
/// has not already been released.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login_close(class: *mut c_void) {
    // SAFETY: the caller's class handle contract.
    unsafe { super::login_cap_state::release(class) };
}
