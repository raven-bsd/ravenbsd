// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getutxuser` C-ABI export; the extended user lookup over the empty database.

use core::ffi::c_char;

/// `getutxuser`.
///
/// # Safety
/// `user` is NULL or NUL terminated; it is not read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutxuser(_user: *const c_char) -> *mut core::ffi::c_void {
    // SAFETY: the errno cell is this thread's.
    unsafe { super::set_errno(super::ENOENT) };
    core::ptr::null_mut()
}
