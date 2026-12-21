// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `cnd_init(3)`.
use core::ffi::c_int;
use raven_libc_thread::{c11, cond::Cond};
#[unsafe(no_mangle)]
pub extern "C" fn cnd_init(cond: *mut Cond) -> c_int {
    if cond.is_null() {
        return 2;
    }
    // SAFETY: cond is non-NULL after the check and exclusively borrowed for initialisation.
    c11::cnd_init(unsafe { &mut *cond })
}
