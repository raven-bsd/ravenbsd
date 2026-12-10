// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `setutxdb` C-ABI export (FreeBSD `lib/libc/gen/getutxent.c`).

use core::ffi::{c_char, c_int};

/// `setutxdb`.
///
/// # Safety
/// `file` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setutxdb(db: c_int, file: *const c_char) -> c_int {
    let name = if file.is_null() {
        None
    } else {
        // SAFETY: the caller's NUL-terminated path.
        Some(unsafe { crate::ffi::cstr::slice(file) })
    };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    match database
        .utmpx
        .setutxdb(&mut super::utmpx_state::RealUtmpIo, db, name)
    {
        Ok(()) => 0,
        Err(error) => super::utmpx_state::fail(error),
    }
}
