// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `lchflags(2)`.

use core::ffi::{c_char, c_int, c_ulong};

/// Change the file flags of the symbolic link `path` itself.
///
/// # Safety
/// `path` is NUL terminated.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lchflags(path: *const c_char, flags: c_ulong) -> c_int {
    if path.is_null() {
        return crate::ffi::ret::int(Err(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EFAULT as u16,
        )));
    }
    let flags = match u32::try_from(flags) {
        Ok(flags) => flags,
        Err(_) => {
            return crate::ffi::ret::int(Err(raven_libc_abi::errno::Errno(
                raven_libc_abi::errno::EINVAL as u16,
            )));
        }
    };
    // SAFETY: the caller's NUL-terminated path contract.
    let path = unsafe { crate::ffi::cstr::slice(path) };
    crate::ffi::ret::platform_int(
        crate::ffi::platform::global()
            .lchflags(path, flags)
            .map(|()| 0),
    )
}
