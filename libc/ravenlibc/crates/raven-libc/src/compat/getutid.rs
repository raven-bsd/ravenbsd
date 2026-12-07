// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getutid` C-ABI export; the legacy utmp id lookup over the empty database.

/// `getutid`.
///
/// # Safety
/// `id` is NULL or the caller's `struct utmp`; it is not read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutid(_id: *const core::ffi::c_void) -> *mut core::ffi::c_void {
    // SAFETY: the errno cell is this thread's.
    unsafe { super::set_errno(super::ENOENT) };
    core::ptr::null_mut()
}
