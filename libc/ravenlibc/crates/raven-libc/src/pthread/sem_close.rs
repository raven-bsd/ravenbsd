// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `sem_close(3)`.
use core::ffi::c_int;

use raven_libc_platform::Errno;
use raven_libc_platform::mem::shm;
use raven_libc_thread::sem;

/// Close a named semaphore.
///
/// # Safety
/// `sem` is a live handle from `sem_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sem_close(sem: *mut sem::Sem) -> c_int {
    if sem.is_null() {
        crate::ffi::errno::set_platform(Errno::EINVAL);
        return -1;
    }
    // SAFETY: sem is non-NULL after the check and points to a live named semaphore.
    if !unsafe { sem::is_named(&*sem) } {
        crate::ffi::errno::set_platform(Errno::EINVAL);
        return -1;
    }
    match shm::sem_close(crate::ffi::platform::global(), sem as usize) {
        Ok(()) => 0,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            -1
        }
    }
}
