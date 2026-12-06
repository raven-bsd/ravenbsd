// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `mkfifo(2)`.
use core::ffi::{c_char, c_int, c_uint};

use raven_libc_abi::errno::{EFAULT, Errno};

/// `AT_FDCWD` for the POSIX wrapper.
const AT_FDCWD: c_int = -100;

/// The export body: forward to `mkfifoat(AT_FDCWD, path, mode)`.
///
/// `create` is the `mkfifoat` entry point; the target export passes the real one and the unit
/// test passes a fake that records the forwarded arguments.
#[cfg(any(target_os = "none", test))]
fn forward_mkfifo(
    path: *const c_char,
    mode: c_uint,
    create: impl FnOnce(c_int, *const c_char, c_uint) -> c_int,
) -> c_int {
    if path.is_null() {
        return crate::ffi::ret::int(Err(Errno(EFAULT as u16)));
    }
    create(AT_FDCWD, path, mode)
}

/// Create a FIFO at `AT_FDCWD` with `mode`; the server applies the umask and mode mask.
///
/// # Safety
/// `path` is NULL or a NUL-terminated string.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkfifo(path: *const c_char, mode: c_uint) -> c_int {
    // The C `mkfifoat` entry point is the same platform call; calling the platform directly keeps
    // the C export's extra frame off the ATF test's small stack (S752-9).
    // SAFETY: the caller's C contract: `path` is NULL or NUL-terminated; `forward_mkfifo` keeps it.
    unsafe {
        forward_mkfifo(path, mode, |dirfd, path, mode| {
            let path = crate::ffi::cstr::slice(path);
            crate::ffi::ret::platform_int(
                crate::ffi::platform::global()
                    .mkfifoat(dirfd, path, mode)
                    .map(|()| 0),
            )
        })
    }
}

#[cfg(test)]
#[path = "mkfifo_ut.rs"]
mod tests;
