// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: C-ABI shell for the legacy getutent export (ticket K600-75). The logic is the
// existing utmpx stub in `raven-libc-compat`; the legacy name is the same ABI contract.
//! `getutent` C-ABI export (ticket K600-75).

/// `getutent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutent() -> *mut core::ffi::c_void {
    // SAFETY: the errno cell is this thread's.
    unsafe { super::set_errno(super::ENOENT) };
    core::ptr::null_mut()
}
