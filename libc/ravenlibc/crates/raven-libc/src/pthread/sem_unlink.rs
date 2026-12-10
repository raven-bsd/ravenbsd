// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `sem_unlink(3)`.
use core::ffi::{c_char, c_int};

use raven_libc_platform::Errno;
use raven_libc_platform::mem::shm;

/// Remove a named semaphore.
///
/// # Safety
/// `name` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_unlink(name: *const c_char) -> c_int {
    if name.is_null() {
        crate::ffi::errno::set_platform(Errno::EINVAL);
        return -1;
    }
    // SAFETY: the caller supplies a NUL-terminated name.
    let bytes = unsafe { crate::ffi::cstr::slice(name) };
    match shm::sem_unlink(crate::ffi::platform::global(), bytes) {
        Ok(()) => 0,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            -1
        }
    }
}
