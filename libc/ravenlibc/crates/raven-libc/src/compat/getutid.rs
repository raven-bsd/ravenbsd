// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getutid` C-ABI export (the legacy id lookup).

use core::ffi::c_void;

/// `getutid`.
///
/// # Safety
/// `id` is NULL or points to the caller's `struct utmp`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutid(id: *const c_void) -> *mut c_void {
    // SAFETY: the C contract supplies NULL or a readable utmp; the decoder copies it.
    let Some(key) = (unsafe { super::utmpx_state::utmp(id) }) else {
        // SAFETY: the errno cell is this thread's.
        unsafe { super::set_errno(super::EINVAL) };
        return core::ptr::null_mut();
    };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    match database
        .legacy
        .getutid(&mut super::utmpx_state::RealUtmpIo, key)
    {
        Ok(Some(record)) => super::utmpx_state::store_utmp(record),
        Ok(None) => core::ptr::null_mut(),
        Err(error) => {
            super::utmpx_state::fail(error);
            core::ptr::null_mut()
        }
    }
}
