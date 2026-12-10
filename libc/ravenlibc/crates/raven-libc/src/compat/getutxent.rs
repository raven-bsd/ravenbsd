// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getutxent` C-ABI export over the real extended database.

use core::ffi::c_void;

/// `getutxent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutxent() -> *mut c_void {
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    match database
        .utmpx
        .getutxent(&mut super::utmpx_state::RealUtmpIo)
    {
        Ok(Some(record)) => super::utmpx_state::store_utmpx(record),
        Ok(None) => core::ptr::null_mut(),
        Err(error) => {
            super::utmpx_state::fail(error);
            core::ptr::null_mut()
        }
    }
}
