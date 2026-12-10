// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getutline_r` C-ABI export.

use core::ffi::{c_int, c_void};

/// `getutline_r`.
///
/// # Safety
/// `line` points to a readable `struct utmp`; `entry` points to a writable
/// `struct utmp`; `result` points to a writable `struct utmp *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getutline_r(
    line: *const c_void,
    entry: *mut c_void,
    result: *mut *mut c_void,
) -> c_int {
    if entry.is_null() || result.is_null() {
        // SAFETY: the errno cell is this thread's.
        unsafe { super::set_errno(super::EINVAL) };
        return -1;
    }
    let Some(key) = (unsafe { super::utmpx_state::utmp(line) }) else {
        // SAFETY: the errno cell is this thread's.
        unsafe { super::set_errno(super::EINVAL) };
        return -1;
    };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    match database
        .legacy
        .getutline(&mut super::utmpx_state::RealUtmpIo, key)
    {
        Ok(Some(found)) => {
            // SAFETY: the caller's writable `struct utmp` and result slot.
            unsafe {
                *entry.cast::<raven_libc_compat::utmpx::Utmp>() = *found;
                *result = entry;
            }
            0
        }
        Ok(None) => {
            // SAFETY: the caller's result slot.
            unsafe { *result = core::ptr::null_mut() };
            // SAFETY: the errno cell is this thread's.
            unsafe { super::set_errno(super::ENOENT) };
            -1
        }
        Err(error) => {
            super::utmpx_state::fail(error);
            -1
        }
    }
}
