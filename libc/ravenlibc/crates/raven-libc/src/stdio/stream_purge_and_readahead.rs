// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `<stdio_ext.h>` buffer-purge alias and readahead byte count.

use core::ffi::{c_int, c_void};

use raven_libc_stdio::ext;

use crate::stdio::file::file;

/// `fpurge`, the `<stdio.h>` alias of `__fpurge`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fpurge(stream: *mut c_void) -> c_int {
    // SAFETY: forwarded caller contract.
    unsafe { crate::stdio::file::__fpurge(stream) }
}

/// `__freadahead`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __freadahead(stream: *mut c_void) -> usize {
    file(stream).map_or(0, ext::__freadahead)
}
