// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `utmpname(3)`: select the legacy utmp database path.
//!
//! NetBSD `lib/libc/gen/utmp.c`: the name must fit `MAXPATHLEN` and must not
//! end in `x` (that spelling is the utmpx database); the selection closes the
//! current stream and returns 1, otherwise 0.

use core::ffi::{c_char, c_int};

/// `utmpname`.
///
/// # Safety
/// `file` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn utmpname(file: *const c_char) -> c_int {
    if file.is_null() {
        return 0;
    }
    // SAFETY: the caller's NUL-terminated path.
    let name = unsafe { crate::ffi::cstr::slice(file) };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    if database
        .legacy
        .set_name(&mut super::utmpx_state::RealUtmpIo, name)
    {
        1
    } else {
        0
    }
}
