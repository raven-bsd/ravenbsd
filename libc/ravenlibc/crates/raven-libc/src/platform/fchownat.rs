// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `fchownat(2)`.
use core::ffi::{c_char, c_int, c_uint};

/// Change ownership relative to `dirfd`; `AT_SYMLINK_NOFOLLOW` selects the no-follow form.
///
/// # Safety
/// `path` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fchownat(
    dirfd: c_int,
    path: *const c_char,
    owner: c_uint,
    group: c_uint,
    flags: c_int,
) -> c_int {
    // SAFETY: the caller's C string contract.
    let path = unsafe { crate::ffi::cstr::slice(path) };
    crate::ffi::ret::int(
        raven_libc_platform::compat::fchownat(
            crate::ffi::platform::global(),
            dirfd,
            path,
            owner,
            group,
            flags,
        )
        .map(|()| 0)
        .map_err(crate::platform::map_error),
    )
}
