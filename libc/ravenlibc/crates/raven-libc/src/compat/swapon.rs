// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `swapon`/`swapoff`: the sys/swap.h C surface. The Raven kernel has no swap
//! device or paging primitive, so both report `ENOSYS` without touching the path.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{ENOSYS, Errno};

/// `swapon`: the kernel has no swap paging primitive.
///
/// # Safety
/// `path` is NULL or a NUL-terminated string; it is never dereferenced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn swapon(_path: *const c_char, _flags: c_int) -> c_int {
    crate::ffi::ret::int(Err(Errno(ENOSYS as u16)))
}

/// `swapoff`: the kernel has no swap paging primitive.
///
/// # Safety
/// `path` is NULL or a NUL-terminated string; it is never dereferenced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn swapoff(_path: *const c_char) -> c_int {
    crate::ffi::ret::int(Err(Errno(ENOSYS as u16)))
}
