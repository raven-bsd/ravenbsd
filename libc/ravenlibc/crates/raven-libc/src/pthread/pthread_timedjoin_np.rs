// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `pthread_timedjoin_np(3)`.
use core::ffi::{c_int, c_void};
use raven_libc_thread::thread::{self};
#[unsafe(no_mangle)]
pub extern "C" fn pthread_timedjoin_np(
    thread: usize,
    out: *mut *mut c_void,
    at: *const raven_libc_abi::structs::Timespec,
) -> c_int {
    match thread::join::timedjoin(
        &raven_libc_thread::raw::SysKernel,
        thread,
        if at.is_null() {
            None
        } else {
            // SAFETY: at is non-NULL when Some and readable for one timespec.
            Some(unsafe { *at })
        },
    ) {
        Ok(value) => {
            if !out.is_null() {
                // SAFETY: out is non-NULL after the check and writable for one thread return value.
                unsafe { *out = value as *mut c_void };
            }
            0
        }
        Err(e) => super::common::err(e),
    }
}
