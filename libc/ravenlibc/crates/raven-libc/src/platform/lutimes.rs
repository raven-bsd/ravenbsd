// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `lutimes(2)`: the `timeval` pair converted by `time::futimes::timespecs`, forwarded to
//! `utimensat` with `AT_SYMLINK_NOFOLLOW` so the link itself is updated (FreeBSD
//! `kern_lutimes`).
use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{EFAULT, Errno};
use raven_libc_abi::fcntl::{AT_FDCWD, AT_SYMLINK_NOFOLLOW};
use raven_libc_abi::structs::Timeval;

/// Set the access and modification times of the symbolic link `path`.
///
/// # Safety
/// `path` is NUL terminated; `times` is NULL or points to two readable `struct timeval`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lutimes(path: *const c_char, times: *const Timeval) -> c_int {
    if path.is_null() {
        return crate::ffi::ret::int(Err(Errno(EFAULT as u16)));
    }
    match crate::time::timespecs(times) {
        Ok(Some(pair)) => {
            // SAFETY: the converted pair is live on this frame.
            unsafe {
                super::utimensat::utimensat(AT_FDCWD, path, pair.as_ptr(), AT_SYMLINK_NOFOLLOW)
            }
        }
        Ok(None) => {
            // SAFETY: a NULL array means "both times are now".
            unsafe {
                super::utimensat::utimensat(AT_FDCWD, path, core::ptr::null(), AT_SYMLINK_NOFOLLOW)
            }
        }
        Err(error) => crate::ffi::ret::int(Err(error)),
    }
}
