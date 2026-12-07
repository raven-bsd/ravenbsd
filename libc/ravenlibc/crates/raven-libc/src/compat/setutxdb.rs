// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `setutxdb` C-ABI export: validate and record the selected extended database.

use core::ffi::{c_char, c_int};

/// `setutxdb`.
///
/// # Safety
/// `file` is NULL or NUL terminated; it is not read because the utmpx backend is
/// the established empty stub.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setutxdb(db: c_int, _file: *const c_char) -> c_int {
    if raven_libc_compat::utmpx::setutxdb(db) {
        0
    } else {
        // SAFETY: the errno cell is this thread's.
        unsafe { super::set_errno(super::EINVAL) };
        -1
    }
}
