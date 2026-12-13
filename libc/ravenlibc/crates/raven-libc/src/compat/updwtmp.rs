// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `updwtmp` C-ABI export (the legacy database append).

use core::ffi::{c_char, c_void};

/// `updwtmp`.
///
/// # Safety
/// `file` is NULL or NUL terminated; `ut` is NULL or points to a readable
/// `struct utmp`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn updwtmp(file: *const c_char, ut: *const c_void) {
    if file.is_null() {
        return;
    }
    // SAFETY: the caller supplies NULL or a readable utmp; the decoder copies it.
    let Some(record) = (unsafe { super::utmpx_state::utmp(ut) }) else {
        return;
    };
    // SAFETY: the caller's NUL-terminated path.
    let path = unsafe { crate::ffi::cstr::slice(file) };
    // SAFETY: the C utmp state is the donor's process-wide stream.
    let mut database = unsafe { super::utmpx_state::db() };
    let _ = database.updwtmp(&mut super::utmpx_state::RealUtmpIo, path, record);
}
