// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `login_getcapbool` C-ABI export.

use core::ffi::{c_char, c_int, c_void};

/// `login_getcapbool`.
///
/// # Safety
/// `capability` is NULL or NUL terminated; the class pointer is opaque and is
/// not dereferenced because there is no login.conf database.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login_getcapbool(
    class: *mut c_void,
    capability: *const c_char,
    default: c_int,
) -> c_int {
    let capability = if capability.is_null() {
        &[][..]
    } else {
        // SAFETY: the caller's NUL-terminated capability.
        unsafe { crate::ffi::cstr::slice(capability) }
    };
    raven_libc_compat::login_cap::login_getcapbool(!class.is_null(), capability, default)
}
