// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `pthread_atfork(3)`.
use core::ffi::c_int;
use raven_libc_thread::thread::atfork;
#[unsafe(no_mangle)]
pub extern "C" fn pthread_atfork(
    prepare: Option<extern "C" fn()>,
    parent: Option<extern "C" fn()>,
    child: Option<extern "C" fn()>,
) -> c_int {
    match atfork::pthread_atfork(prepare, parent, child) {
        Ok(()) => 0,
        Err(e) => super::common::err(e),
    }
}
