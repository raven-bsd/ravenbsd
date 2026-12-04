// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `pthread_rwlockattr_setkind_np(3)`: the glibc rwlock preference knob.
use core::ffi::c_int;

use raven_libc_thread::rwlock as r;

#[unsafe(no_mangle)]
pub extern "C" fn pthread_rwlockattr_setkind_np(attr: *mut r::RwLockAttr, kind: c_int) -> c_int {
    if attr.is_null() {
        return 22;
    }
    // SAFETY: attr is non-NULL after the check and writable for one rwlock attribute.
    match r::attr_setkind_np(unsafe { &mut *attr }, kind) {
        Ok(()) => 0,
        Err(error) => error.0 as c_int,
    }
}
