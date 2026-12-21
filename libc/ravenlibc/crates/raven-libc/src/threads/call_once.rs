// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `call_once(3)`.
use raven_libc_thread::c11;
use raven_libc_thread::raw::SysKernel;
use raven_libc_thread::thread::once::Once;
#[unsafe(no_mangle)]
pub extern "C" fn call_once(flag: *mut Once, function: Option<extern "C" fn()>) {
    if flag.is_null() {
        return;
    }
    let Some(function) = function else {
        return;
    };
    // SAFETY: the caller supplies the live once flag.
    c11::call_once(&SysKernel, unsafe { &*flag }, || function());
}
