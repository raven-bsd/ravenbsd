// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `updwtmp` C-ABI export over the empty wtmp database.

use core::ffi::{c_char, c_void};

/// `updwtmp`.
///
/// # Safety
/// `file` is NULL or NUL terminated; `ut` is NULL or the caller's record. Neither
/// is read because the wtmp database is the established empty stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn updwtmp(_file: *const c_char, _ut: *const c_void) {
    raven_libc_compat::utmpx::updwtmp(&[], &[]);
}
