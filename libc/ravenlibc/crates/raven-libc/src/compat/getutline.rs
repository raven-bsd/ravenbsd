// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: C-ABI shell for the legacy getutline export (ticket K600-75).
//! `getutline` C-ABI export (ticket K600-75).

/// `getutline`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutline(_line: *const core::ffi::c_void) -> *mut core::ffi::c_void {
    // SAFETY: the errno cell is this thread's.
    unsafe { super::set_errno(super::ENOENT) };
    core::ptr::null_mut()
}
