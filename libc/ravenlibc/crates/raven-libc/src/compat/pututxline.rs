// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `pututxline` C-ABI export over the real extended database.

use core::ffi::c_void;

/// `pututxline`.
///
/// # Safety
/// `line` is NULL or points to the caller's readable `struct utmpx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pututxline(line: *const c_void) -> *mut c_void {
    // SAFETY: the C contract supplies NULL or a readable utmpx; the decoder copies it.
    let Some(record) = (unsafe { super::utmpx_state::utmpx(line) }) else {
        // SAFETY: the errno cell is this thread's.
        unsafe { super::set_errno(super::EINVAL) };
        return core::ptr::null_mut();
    };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    match database
        .utmpx
        .pututxline(&mut super::utmpx_state::RealUtmpIo, record)
    {
        Ok(record) => super::utmpx_state::store_utmpx(record),
        Err(error) => {
            super::utmpx_state::fail(error);
            core::ptr::null_mut()
        }
    }
}
