// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `linkat(2)`.
use core::ffi::{c_char, c_int};

/// Create a hard link relative to two directory descriptors.
///
/// # Safety
/// Both path pointers are NULL or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn linkat(
    olddirfd: c_int,
    oldpath: *const c_char,
    newdirfd: c_int,
    newpath: *const c_char,
    flags: c_int,
) -> c_int {
    // SAFETY: the caller's C string contract.
    let oldpath = unsafe { crate::ffi::cstr::slice(oldpath) };
    // SAFETY: the caller's C string contract.
    let newpath = unsafe { crate::ffi::cstr::slice(newpath) };
    crate::ffi::ret::int(
        raven_libc_platform::compat::linkat(
            crate::ffi::platform::global(),
            olddirfd,
            oldpath,
            newdirfd,
            newpath,
            flags,
        )
        .map(|()| 0)
        .map_err(crate::platform::map_error),
    )
}
