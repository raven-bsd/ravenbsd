// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `renameat(2)`.
use core::ffi::{c_char, c_int};

/// Rename a path relative to two directories; `AT_FDCWD` selects the current directory.
///
/// # Safety
/// Both path pointers are NULL or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renameat(
    olddirfd: c_int,
    oldpath: *const c_char,
    newdirfd: c_int,
    newpath: *const c_char,
) -> c_int {
    // SAFETY: the caller's C string contract.
    let oldpath = unsafe { crate::ffi::cstr::slice(oldpath) };
    // SAFETY: the caller's C string contract.
    let newpath = unsafe { crate::ffi::cstr::slice(newpath) };
    crate::ffi::ret::int(
        crate::ffi::platform::global()
            .renameat(olddirfd, oldpath, newdirfd, newpath)
            .map(|()| 0)
            .map_err(crate::platform::map_error),
    )
}
