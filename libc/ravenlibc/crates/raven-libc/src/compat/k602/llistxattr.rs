// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::{c_char, c_int, c_void};

/// `llistxattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llistxattr(
    _path: *const c_char,
    _list: *mut c_char,
    _size: usize,
) -> isize {
    xattr_unsupported()
}

/// `setxattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setxattr(
    _path: *const c_char,
    _name: *const c_char,
    _value: *const c_void,
    _size: usize,
    _flags: c_int,
) -> c_int {
    unsupported()
}

/// `lsetxattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsetxattr(
    _path: *const c_char,
    _name: *const c_char,
    _value: *const c_void,
    _size: usize,
    _flags: c_int,
) -> c_int {
    unsupported()
}

/// `fsetxattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fsetxattr(
    _fd: c_int,
    _name: *const c_char,
    _value: *const c_void,
    _size: usize,
    _flags: c_int,
) -> c_int {
    unsupported()
}
