// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `logwtmp` C-ABI export (NetBSD `lib/libutil/logwtmp.c`).

use core::ffi::c_char;

fn c_string(pointer: *const c_char) -> &'static [u8] {
    if pointer.is_null() {
        &[]
    } else {
        // SAFETY: the caller's NUL-terminated string.
        unsafe { crate::ffi::cstr::slice(pointer) }
    }
}

/// `logwtmp`.
///
/// # Safety
/// The three pointers are NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn logwtmp(line: *const c_char, name: *const c_char, host: *const c_char) {
    let line = c_string(line);
    let name = c_string(name);
    let host = c_string(host);
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    database.logwtmp(&mut super::utmpx_state::RealUtmpIo, line, name, host);
}
