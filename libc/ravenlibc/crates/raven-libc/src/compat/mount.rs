// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mount`/`umount`/`umount2`: the sys/mount.h C surface. The Raven mount
//! service has no kernel mount primitive exposed to this ABI, so the calls
//! report `ENOSYS` without touching the caller strings.

use core::ffi::{c_char, c_int, c_void};

use raven_libc_abi::errno::{ENOSYS, Errno};

fn unsupported() -> c_int {
    crate::ffi::ret::int(Err(Errno(ENOSYS as u16)))
}

/// `mount`: no kernel mount primitive is exposed.
///
/// # Safety
/// The pointer arguments are never dereferenced by this unsupported path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mount(
    _source: *const c_char,
    _target: *const c_char,
    _filesystemtype: *const c_char,
    _mountflags: u64,
    _data: *const c_void,
) -> c_int {
    unsupported()
}

/// `umount`: no kernel mount primitive is exposed.
///
/// # Safety
/// The path is never dereferenced by this unsupported path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn umount(_target: *const c_char) -> c_int {
    unsupported()
}

/// `umount2`: no kernel mount primitive is exposed.
///
/// # Safety
/// The path is never dereferenced by this unsupported path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn umount2(_target: *const c_char, _flags: c_int) -> c_int {
    unsupported()
}
