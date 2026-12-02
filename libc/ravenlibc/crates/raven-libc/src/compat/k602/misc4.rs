// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::{c_char, c_int};

/// `crypt_checkpass`: no password database primitive in the libc; `-1` with `ENOSYS`.
///
/// # Safety
/// The C crypt_checkpass contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crypt_checkpass(_password: *const c_char, _hash: *const c_char) -> c_int {
    enosys()
}

/// The `asprintf` trampoline target: no formatting allocation path yet.
///
/// # Safety
/// The trampoline built `list`; `strp` is writable and `format` is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vasprintf(
    strp: *mut *mut c_char,
    _format: *const c_char,
    _list: *mut crate::stdio::va::List,
) -> c_int {
    if !strp.is_null() {
        // SAFETY: the caller's writable output pointer.
        unsafe { *strp = core::ptr::null_mut() };
    }
    enosys()
}
