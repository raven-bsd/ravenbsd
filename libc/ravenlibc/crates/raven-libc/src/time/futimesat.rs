// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `futimesat(2)`.
//!
//! The `timeval` pair is converted once by [`super::futimes::timespecs`] (FreeBSD
//! `getutimes`) and forwarded to `utimensat` with no flags, which follows symlinks
//! like FreeBSD `kern_utimesat`. A NULL pair means "now". FreeBSD `kern_utimesat`
//! resolves `path` through `namei`, so a NULL path is `EFAULT`.
use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{EFAULT, Errno};
use raven_libc_abi::structs::{Timespec, Timeval};

use super::futimes::timespecs;

/// Forward the converted pair to the `utimensat` entry point.
fn forward_futimesat(
    dirfd: c_int,
    path: *const c_char,
    times: *const Timeval,
    set: impl FnOnce(c_int, *const c_char, *const Timespec, c_int) -> c_int,
) -> c_int {
    let converted = match timespecs(times) {
        Ok(converted) => converted,
        Err(error) => return crate::ffi::ret::int(Err(error)),
    };
    if path.is_null() {
        return crate::ffi::ret::int(Err(Errno(EFAULT as u16)));
    }
    let (pointer, flags) = match converted {
        Some(pair) => (pair.as_ptr(), 0),
        None => (core::ptr::null(), 0),
    };
    set(dirfd, path, pointer, flags)
}

/// Set the access and modification times of `path` relative to `dirfd`.
///
/// # Safety
/// `path` is NULL or a NUL-terminated string; `times` is NULL or points to two
/// readable `struct timeval`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn futimesat(
    dirfd: c_int,
    path: *const c_char,
    times: *const Timeval,
) -> c_int {
    forward_futimesat(dirfd, path, times, |dirfd, path, times, flags| {
        // SAFETY: `times` is NULL or the converted pair on this frame.
        unsafe { crate::platform::utimensat::utimensat(dirfd, path, times.cast(), flags) }
    })
}

#[cfg(test)]
#[path = "futimesat_ut.rs"]
mod tests;
