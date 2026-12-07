// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `logwtmp` C-ABI export over the empty wtmp database.

use core::ffi::c_char;

/// `logwtmp`.
///
/// # Safety
/// The three pointers are NULL or NUL terminated; they are not read because the
/// wtmp database is the established empty stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn logwtmp(_line: *const c_char, _name: *const c_char, _host: *const c_char) {
    raven_libc_compat::utmpx::logwtmp(&[], &[], &[]);
}
