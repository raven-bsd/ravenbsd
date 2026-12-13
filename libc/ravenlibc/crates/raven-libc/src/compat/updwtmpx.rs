// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `updwtmpx` C-ABI export (NetBSD `lib/libc/gen/utmpx.c`).

use core::ffi::{c_char, c_void};

/// `updwtmpx`.
///
/// # Safety
/// `file` is NULL or NUL terminated; `line` is NULL or points to a readable
/// `struct utmpx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn updwtmpx(file: *const c_char, line: *const c_void) {
    if file.is_null() {
        return;
    }
    // SAFETY: the caller supplies NULL or a readable utmpx; the decoder copies it.
    let Some(record) = (unsafe { super::utmpx_state::utmpx(line) }) else {
        return;
    };
    // SAFETY: the caller's NUL-terminated path.
    let path = unsafe { crate::ffi::cstr::slice(file) };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    let _ = database.updwtmpx(&mut super::utmpx_state::RealUtmpIo, path, record);
}
