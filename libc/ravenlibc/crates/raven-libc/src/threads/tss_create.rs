// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `tss_create(3)`.
use core::ffi::{c_int, c_void};
use raven_libc_thread::c11;
use raven_libc_thread::raw::SysKernel;
#[unsafe(no_mangle)]
pub extern "C" fn tss_create(
    key: *mut u32,
    destructor: Option<extern "C" fn(*mut c_void)>,
) -> c_int {
    if key.is_null() {
        return 2;
    }
    let (code, value) = c11::tss_create(&SysKernel, destructor);
    if code == 0 {
        // SAFETY: key is non-NULL after the check and writable for one tss_t.
        unsafe { *key = value };
    }
    code
}
