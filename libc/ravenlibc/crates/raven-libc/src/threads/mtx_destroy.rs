// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `mtx_destroy(3)`.
use raven_libc_thread::{c11, mutex::Mutex};
#[unsafe(no_mangle)]
pub extern "C" fn mtx_destroy(mutex: *mut Mutex) {
    if !mutex.is_null() {
        // SAFETY: mutex is non-NULL after the check and points to a live initialised mutex.
        c11::mtx_destroy(unsafe { &*mutex });
    }
}
