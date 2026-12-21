// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `mtx_unlock(3)`.
use core::ffi::c_int;
use raven_libc_thread::raw::SysKernel;
use raven_libc_thread::{c11, mutex::Mutex};
#[unsafe(no_mangle)]
pub extern "C" fn mtx_unlock(mutex: *mut Mutex) -> c_int {
    if mutex.is_null() {
        return 2;
    }
    // SAFETY: mutex is non-NULL after the check and points to a live locked mutex.
    c11::mtx_unlock(&SysKernel, unsafe { &*mutex })
}
