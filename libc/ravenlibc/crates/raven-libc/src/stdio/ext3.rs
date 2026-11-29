// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `<stdio_ext.h>` C exports, member 3.

use core::ffi::c_void;

use raven_libc_stdio::ext;

use crate::stdio::ext_support::{bad_stream, unit};
use crate::stdio::file::file;

/// `__fpending`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fpending(stream: *mut c_void) -> usize {
    file(stream).map_or(0, ext::__fpending)
}

/// `__fpurge`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fpurge(stream: *mut c_void) -> core::ffi::c_int {
    let Some(target) = file(stream) else {
        return bad_stream();
    };
    unit(ext::__fpurge(target))
}

/// `fpurge`, the `<stdio.h>` alias of `__fpurge`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fpurge(stream: *mut c_void) -> core::ffi::c_int {
    // SAFETY: forwarded caller contract.
    unsafe { __fpurge(stream) }
}

/// `__freadahead`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __freadahead(stream: *mut c_void) -> usize {
    file(stream).map_or(0, ext::__freadahead)
}
