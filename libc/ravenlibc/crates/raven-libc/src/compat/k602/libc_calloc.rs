// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::{c_char, c_int, c_void};

/// `__libc_calloc`: the libc allocation alias.
#[unsafe(no_mangle)]
pub extern "C" fn __libc_calloc(count: usize, size: usize) -> *mut c_void {
    crate::malloc::calloc::calloc(count, size)
}

/// `mincore`: no Raven mapping-residency primitive.
///
/// # Safety
/// The pointer follows the C mincore contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mincore(_addr: *mut c_void, _length: usize, _vec: *mut u8) -> c_int {
    enosys()
}

/// `glob64`: no 64-bit glob variant; the 32-bit `glob` remains the supported surface.
///
/// # Safety
/// The pointer follows the C glob contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glob64(
    _pattern: *const c_char,
    _flags: c_int,
    _errfunc: *mut c_void,
    _pglob: *mut c_void,
) -> c_int {
    enosys()
}

/// `statx`: no statx record in the Raven VFS contract.
///
/// # Safety
/// The pointer follows the C statx contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn statx(
    _dirfd: c_int,
    _path: *const c_char,
    _flags: c_int,
    _mask: u32,
    _statxbuf: *mut c_void,
) -> c_int {
    enosys()
}
