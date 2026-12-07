// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `auth_timeok` C-ABI export.

use core::ffi::{c_int, c_void};

/// `auth_timeok`.
///
/// # Safety
/// The class pointer is opaque and is not dereferenced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn auth_timeok(class: *mut c_void, when: i64) -> c_int {
    raven_libc_compat::login_cap::auth_timeok(!class.is_null(), when)
}
