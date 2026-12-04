// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `fchflags(2)`.

use core::ffi::{c_int, c_ulong};

/// Change the file flags of the open file `fd`.
///
/// # Safety
/// `fd` is a descriptor owned by the caller; no pointer is dereferenced.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fchflags(fd: c_int, flags: c_ulong) -> c_int {
    let flags = match u32::try_from(flags) {
        Ok(flags) => flags,
        Err(_) => {
            return crate::ffi::ret::int(Err(raven_libc_abi::errno::Errno(
                raven_libc_abi::errno::EINVAL as u16,
            )));
        }
    };
    crate::ffi::ret::platform_int(
        crate::ffi::platform::global()
            .fchflags(fd, flags)
            .map(|()| 0),
    )
}
