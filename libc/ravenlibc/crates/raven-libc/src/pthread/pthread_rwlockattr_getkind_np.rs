// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `pthread_rwlockattr_getkind_np(3)`: the reader-preferring kind.
use core::ffi::c_int;

use raven_libc_thread::rwlock as r;

#[unsafe(no_mangle)]
pub extern "C" fn pthread_rwlockattr_getkind_np(
    attr: *const r::RwLockAttr,
    kind: *mut c_int,
) -> c_int {
    if attr.is_null() || kind.is_null() {
        return 22;
    }
    // SAFETY: both pointers are non-NULL after the check and owned by the caller.
    unsafe { *kind = r::attr_getkind_np(&*attr) };
    0
}
