// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `utmpxname(3)`: select the extended database path.
//!
//! NetBSD `lib/libc/gen/utmpx.c`: the name must fit `MAXPATHLEN` and end in
//! `x`; the selection closes the current stream and returns 1, otherwise 0.

use core::ffi::{c_char, c_int};

/// `utmpxname`.
///
/// # Safety
/// `file` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn utmpxname(file: *const c_char) -> c_int {
    if file.is_null() {
        return 0;
    }
    // SAFETY: the caller's NUL-terminated path.
    let name = unsafe { crate::ffi::cstr::slice(file) };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    if database
        .utmpx
        .set_name(&mut super::utmpx_state::RealUtmpIo, name)
    {
        1
    } else {
        0
    }
}
