// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getutxuser` C-ABI export (FreeBSD's `getutxuser` extension).

use core::ffi::{c_char, c_void};

/// `getutxuser`.
///
/// # Safety
/// `user` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutxuser(user: *const c_char) -> *mut c_void {
    if user.is_null() {
        // SAFETY: the errno cell is this thread's.
        unsafe { super::set_errno(super::EINVAL) };
        return core::ptr::null_mut();
    }
    // SAFETY: the caller's NUL-terminated user name.
    let name = unsafe { crate::ffi::cstr::slice(user) };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    match database
        .utmpx
        .getutxuser(&mut super::utmpx_state::RealUtmpIo, name)
    {
        Ok(Some(record)) => super::utmpx_state::store_utmpx(record),
        Ok(None) => core::ptr::null_mut(),
        Err(error) => {
            super::utmpx_state::fail(error);
            core::ptr::null_mut()
        }
    }
}
