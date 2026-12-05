// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `utimensat(2)`: set both timestamps relative to `dirfd`, optionally without following a
//! final symlink. The POSIX `UTIME_NOW`/`UTIME_OMIT` sentinels are the FreeBSD `-1`/`-2`
//! values (`libc/ravenlibc/abi/stat.toml`). The filesystem protocol carries whole seconds;
//! the caller's sub-second field is validated and truncated to that wire precision, matching
//! `Platform::utime`.
use core::ffi::{c_char, c_int};

use raven_libc_abi::fcntl::AT_SYMLINK_NOFOLLOW;
use raven_libc_abi::structs::Timespec;
use raven_libc_platform::{Errno, TimeUpdate, decode_time};

/// Decode the two-entry POSIX array; a NULL pointer means both times are "now".
pub(crate) fn decode(times: *const Timespec) -> Result<(TimeUpdate, TimeUpdate), Errno> {
    if times.is_null() {
        return Ok((TimeUpdate::Now, TimeUpdate::Now));
    }
    // SAFETY: the C contract for utimensat/futimens supplies two readable timespecs.
    let pair = unsafe { &*times.cast::<[Timespec; 2]>() };
    Ok((
        decode_time(pair[0].tv_sec, pair[0].tv_nsec)?,
        decode_time(pair[1].tv_sec, pair[1].tv_nsec)?,
    ))
}

/// `utimensat(dirfd, path, times, flags)`.
///
/// # Safety
/// `path` is NUL terminated; `times` is NULL or points to two readable `struct timespec`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn utimensat(
    dirfd: c_int,
    path: *const c_char,
    times: *const Timespec,
    flags: c_int,
) -> c_int {
    if path.is_null() {
        return crate::compat::k602::fail(Errno::EFAULT);
    }
    if flags & !AT_SYMLINK_NOFOLLOW != 0 {
        return crate::compat::k602::fail(Errno::EINVAL);
    }
    let (atime, mtime) = match decode(times) {
        Ok(pair) => pair,
        Err(error) => return crate::compat::k602::fail(error),
    };
    // SAFETY: the caller's NUL-terminated path contract.
    let path = unsafe { crate::ffi::cstr::slice(path) };
    match crate::ffi::platform::global().utimensat(
        dirfd,
        path,
        atime,
        mtime,
        flags & AT_SYMLINK_NOFOLLOW == 0,
    ) {
        Ok(()) => 0,
        Err(error) => crate::compat::k602::fail(error),
    }
}
