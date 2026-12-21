// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `pthread_mutexattr_getprotocol(3)`.
use raven_libc_thread::mutex as m;
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutexattr_getprotocol(
    attr: *const m::MutexAttr,
    out: *mut core::ffi::c_int,
) -> core::ffi::c_int {
    if attr.is_null() || out.is_null() {
        return 22;
    }
    // SAFETY: the caller provides a readable attribute and a writable out slot.
    unsafe { *out = m::attr_getprotocol(&*attr) };
    0
}
