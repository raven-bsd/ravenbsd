// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `thrd_equal(3)`.
use core::ffi::c_int;
use raven_libc_thread::c11;
#[unsafe(no_mangle)]
pub extern "C" fn thrd_equal(a: usize, b: usize) -> c_int {
    i32::from(c11::thrd_equal(a, b))
}
