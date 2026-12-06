// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `<stdio_ext.h>` flush, lock-mode and stream-direction C exports.

use core::ffi::{c_int, c_void};

use raven_libc_stdio::ext;

use crate::stdio::ext_support::{bad_stream, unit};
use crate::stdio::file::file;
use crate::stdio::streams::streams;

/// `_flushlbf`.
#[unsafe(no_mangle)]
pub extern "C" fn _flushlbf() {
    if let Err(raven_libc_stdio::Fail::Errno(error)) = ext::_flushlbf(streams().state()) {
        crate::ffi::errno::set(error);
    }
}

/// `__fsetlocking`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fsetlocking(stream: *mut c_void, kind: c_int) -> c_int {
    let Some(target) = file(stream) else {
        return bad_stream();
    };
    ext::__fsetlocking(target, kind)
}

/// `__fwriting`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fwriting(stream: *mut c_void) -> c_int {
    file(stream).map_or(0, |target| i32::from(ext::__fwriting(target)))
}

/// `__freading`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __freading(stream: *mut c_void) -> c_int {
    file(stream).map_or(0, |target| i32::from(ext::__freading(target)))
}
