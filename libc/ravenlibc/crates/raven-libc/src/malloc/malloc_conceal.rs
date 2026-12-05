// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `malloc_conceal(3)`.
use core::ffi::c_void;

/// Allocate `size` bytes from the concealed pool.
#[unsafe(no_mangle)]
pub extern "C" fn malloc_conceal(size: usize) -> *mut c_void {
    crate::malloc::heap::api().malloc_conceal(size) as *mut c_void
}
