// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::{c_char, c_int, c_void};

/// `getxattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getxattr(
    _path: *const c_char,
    _name: *const c_char,
    _value: *mut c_void,
    _size: usize,
) -> isize {
    xattr_unsupported()
}

/// `lgetxattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lgetxattr(
    _path: *const c_char,
    _name: *const c_char,
    _value: *mut c_void,
    _size: usize,
) -> isize {
    xattr_unsupported()
}

/// `fgetxattr`: validate the descriptor, then the unsupported xattr primitive.
///
/// # Safety
/// `name`, `value` follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fgetxattr(
    fd: c_int,
    _name: *const c_char,
    _value: *mut c_void,
    _size: usize,
) -> isize {
    // SAFETY: the platform global is a process-wide table; `get` only reads the descriptor state.
    if unsafe { crate::ffi::platform::global().get(fd) }.is_err() {
        return fail(Errno::EBADF) as isize;
    }
    xattr_unsupported()
}

/// `listxattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn listxattr(
    _path: *const c_char,
    _list: *mut c_char,
    _size: usize,
) -> isize {
    xattr_unsupported()
}
