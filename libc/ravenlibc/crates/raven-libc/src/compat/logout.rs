// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `logout` C-ABI export (NetBSD `lib/libutil/logout.c`).

use core::ffi::{c_char, c_int};

/// `logout`.
///
/// # Safety
/// `line` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn logout(line: *const c_char) -> c_int {
    if line.is_null() {
        return 0;
    }
    // SAFETY: the caller's NUL-terminated line.
    let line = unsafe { crate::ffi::cstr::slice(line) };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    database.logout(&mut super::utmpx_state::RealUtmpIo, line)
}
