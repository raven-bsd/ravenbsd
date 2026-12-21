// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `cnd_destroy(3)`.
use raven_libc_thread::{c11, cond::Cond};
#[unsafe(no_mangle)]
pub extern "C" fn cnd_destroy(cond: *mut Cond) {
    if !cond.is_null() {
        // SAFETY: cond is non-NULL after the check and points to a live initialised condition variable.
        c11::cnd_destroy(unsafe { &*cond });
    }
}
