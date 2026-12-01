// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! C entry points for the residual `<stdio_ext.h>` queries.
//!
//! The archive contract allows at most four global text symbols per member and Rust partitions
//! codegen units per module, so the exports are split across two small submodules.

/// Locking-mode and read/write-direction queries.
pub mod q {
    use core::ffi::{c_int, c_void};

    /// `__fsetlocking`: select the stdio locking mode and return the previous one.
    ///
    /// # Safety
    /// `stream` is NULL or a FILE from this libc.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn __fsetlocking(stream: *mut c_void, kind: c_int) -> c_int {
        super::super::file(stream).map_or(
            raven_libc_stdio::ext::FSETLOCKING_INTERNAL,
            |target| raven_libc_stdio::ext::__fsetlocking(target, kind),
        )
    }

    /// `__freading`: whether the stream was last used for reading.
    ///
    /// # Safety
    /// `stream` is NULL or a FILE from this libc.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn __freading(stream: *mut c_void) -> c_int {
        super::super::file(stream)
            .map_or(0, |target| c_int::from(raven_libc_stdio::ext::__freading(target)))
    }

    /// `__fwriting`: whether the stream was last used for writing.
    ///
    /// # Safety
    /// `stream` is NULL or a FILE from this libc.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn __fwriting(stream: *mut c_void) -> c_int {
        super::super::file(stream)
            .map_or(0, |target| c_int::from(raven_libc_stdio::ext::__fwriting(target)))
    }
}

/// Buffered-read quantity and buffer-discard exports.
pub mod r {
    use core::ffi::{c_char, c_int, c_void};

    /// `__freadahead`: bytes available in the read buffer.
    ///
    /// # Safety
    /// `stream` is NULL or a FILE from this libc.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn __freadahead(stream: *mut c_void) -> usize {
        super::super::file(stream)
            .map_or(0, |target| raven_libc_stdio::ext::__freadahead(target))
    }

    /// `fpurge`: discard buffered input and output without writing.
    ///
    /// # Safety
    /// `stream` is NULL or a FILE from this libc.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn fpurge(stream: *mut c_void) -> c_int {
        let Some(target) = super::super::file(stream) else {
            return 0;
        };
        match raven_libc_stdio::fpurge(target) {
            Ok(()) => 0,
            Err(error) => super::super::fail_int(error),
        }
    }

    /// `__freadptr`: the pending read window and its length.
    ///
    /// # Safety
    /// `stream` is NULL or a FILE from this libc; `length` is NULL or writable.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn __freadptr(stream: *mut c_void, length: *mut usize) -> *const c_char {
        let window = super::super::file(stream).map_or(&[][..], |target| target.read_window());
        if !length.is_null() {
            // SAFETY: the caller supplies a writable size_t, per the C contract.
            unsafe { *length = window.len() };
        }
        if window.is_empty() {
            core::ptr::null()
        } else {
            window.as_ptr().cast()
        }
    }

    /// `__freadptrinc`: consume `inc` buffered bytes.
    ///
    /// # Safety
    /// `stream` is NULL or a FILE from this libc.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn __freadptrinc(stream: *mut c_void, inc: usize) {
        if let Some(target) = super::super::file(stream) {
            raven_libc_stdio::ext::__freadptrinc(target, inc);
        }
    }
}
