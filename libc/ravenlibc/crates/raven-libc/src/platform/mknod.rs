// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `mknod(2)`.
use core::ffi::{c_char, c_int, c_uint, c_ulonglong};

use raven_libc_abi::errno::{EFAULT, Errno};

/// `AT_FDCWD` for the POSIX wrapper.
const AT_FDCWD: c_int = -100;

/// The export body: forward to `mknodat(AT_FDCWD, path, mode, dev)`.
///
/// `create` is the `mknodat` entry point; the target export passes the real one and the unit
/// test passes a fake that records the forwarded arguments.
#[cfg(any(target_os = "none", test))]
fn forward_mknod(
    path: *const c_char,
    mode: c_uint,
    dev: c_ulonglong,
    create: impl FnOnce(c_int, *const c_char, c_uint, c_ulonglong) -> c_int,
) -> c_int {
    if path.is_null() {
        return crate::ffi::ret::int(Err(Errno(EFAULT as u16)));
    }
    create(AT_FDCWD, path, mode, dev)
}

/// Create a special file at `AT_FDCWD` with `mode` and `dev`.
///
/// # Safety
/// `path` is NULL or a NUL-terminated string.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mknod(path: *const c_char, mode: c_uint, dev: c_ulonglong) -> c_int {
    // The C `mknodat` entry point is the same platform call; calling the platform directly keeps
    // the C export's extra frame off the ATF test's small stack (S752-9).
    // SAFETY: the caller's C contract: `path` is NULL or NUL-terminated; `forward_mknod` keeps it.
    unsafe {
        forward_mknod(path, mode, dev, |dirfd, path, mode, dev| {
            let Ok(dev) = u32::try_from(dev) else {
                return crate::ffi::ret::int(Err(Errno(raven_libc_abi::errno::EOVERFLOW as u16)));
            };
            let path = crate::ffi::cstr::slice(path);
            crate::ffi::ret::platform_int(
                crate::ffi::platform::global()
                    .mknodat(dirfd, path, mode, dev)
                    .map(|()| 0),
            )
        })
    }
}

#[cfg(test)]
#[path = "mknod_ut.rs"]
mod tests;
