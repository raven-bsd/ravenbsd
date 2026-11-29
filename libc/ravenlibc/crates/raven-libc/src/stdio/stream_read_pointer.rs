// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `<stdio_ext.h>` direct read-buffer pointer and pointer advance.

use core::ffi::{c_char, c_void};

use raven_libc_stdio::ext;

use crate::stdio::file::file;

/// `__freadptr`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc; `size` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __freadptr(stream: *mut c_void, size: *mut usize) -> *const c_char {
    let Some(target) = file(stream) else {
        if !size.is_null() {
            // SAFETY: the caller granted a writable size_t.
            unsafe { *size = 0 };
        }
        return core::ptr::null();
    };
    let Some((offset, length)) = ext::__freadptr(target) else {
        if !size.is_null() {
            // SAFETY: the caller granted a writable size_t.
            unsafe { *size = 0 };
        }
        return core::ptr::null();
    };
    if !size.is_null() {
        // SAFETY: the caller granted a writable size_t.
        unsafe { *size = length };
    }
    target
        .region()
        .get(offset..)
        .map_or(core::ptr::null(), |rest| rest.as_ptr().cast())
}

/// `__freadptrinc`.
///
/// # Safety
/// `stream` is a `FILE *` from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __freadptrinc(stream: *mut c_void, increment: usize) {
    if let Some(target) = file(stream) {
        ext::__freadptrinc(target, increment);
    }
}
