// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `pthread_barrierattr_setpshared(3)`.
use raven_libc_thread::barrier as b;
#[unsafe(no_mangle)]
pub extern "C" fn pthread_barrierattr_setpshared(
    attr: *mut b::BarrierAttr,
    value: core::ffi::c_int,
) -> core::ffi::c_int {
    if attr.is_null() {
        return 22;
    }
    match b::attr_setpshared(
        &raven_libc_thread::raw::SysKernel,
        // SAFETY: attr is non-NULL after the check and exclusively borrowed for the call.
        unsafe { &mut *attr },
        value,
    ) {
        Ok(()) => 0,
        Err(e) => super::common::err(e),
    }
}
