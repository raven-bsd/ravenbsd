// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `fchmodat(2)`.
use core::ffi::{c_char, c_int, c_uint};

/// Change the mode of a path relative to `dirfd`.
///
/// # Safety
/// `path` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fchmodat(
    dirfd: c_int,
    path: *const c_char,
    mode: c_uint,
    flags: c_int,
) -> c_int {
    // SAFETY: the caller's C string contract.
    let path = unsafe { crate::ffi::cstr::slice(path) };
    crate::ffi::ret::int(
        raven_libc_platform::compat::fchmodat(
            crate::ffi::platform::global(),
            dirfd,
            path,
            mode,
            flags,
        )
        .map(|()| 0)
        .map_err(crate::platform::map_error),
    )
}
