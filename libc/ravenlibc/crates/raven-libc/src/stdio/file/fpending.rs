// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `__fpending` and `__fpurge`: the buffered-stream extension back ends.

use core::ffi::{c_int, c_void};

use super::{fail_int, file};

/// `__fpending`: bytes pending in the stream's output buffer.
///
/// # Safety
/// `stream` is NULL or a FILE from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fpending(stream: *mut c_void) -> usize {
    file(stream).map_or(0, |target| raven_libc_stdio::ext::__fpending(target))
}

/// `__fpurge`: discard buffered input and output without writing.
///
/// # Safety
/// `stream` is NULL or a FILE from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fpurge(stream: *mut c_void) -> c_int {
    let Some(target) = file(stream) else {
        return 0;
    };
    match raven_libc_stdio::ext::__fpurge(target) {
        Ok(()) => 0,
        Err(error) => fail_int(error),
    }
}
