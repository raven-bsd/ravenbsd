// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::{c_char, c_int};

/// `flistxattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flistxattr(_fd: c_int, _list: *mut c_char, _size: usize) -> isize {
    xattr_unsupported()
}

/// `removexattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn removexattr(_path: *const c_char, _name: *const c_char) -> c_int {
    unsupported()
}

/// `lremovexattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lremovexattr(_path: *const c_char, _name: *const c_char) -> c_int {
    unsupported()
}

/// `fremovexattr`.
///
/// # Safety
/// The pointer arguments follow the C xattr contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fremovexattr(_fd: c_int, _name: *const c_char) -> c_int {
    unsupported()
}
