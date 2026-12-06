// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `<stdio_ext.h>` readable/writable capability, line-buffer state and buffer size exports.

use core::ffi::{c_int, c_void};

use raven_libc_stdio::ext;

use crate::stdio::file::file;

/// `__freadable`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __freadable(stream: *mut c_void) -> c_int {
    file(stream).map_or(0, |target| i32::from(ext::__freadable(target)))
}

/// `__fwritable`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fwritable(stream: *mut c_void) -> c_int {
    file(stream).map_or(0, |target| i32::from(ext::__fwritable(target)))
}

/// `__flbf`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __flbf(stream: *mut c_void) -> c_int {
    file(stream).map_or(0, |target| i32::from(ext::__flbf(target)))
}

/// `__fbufsize`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fbufsize(stream: *mut c_void) -> usize {
    file(stream).map_or(0, ext::__fbufsize)
}
