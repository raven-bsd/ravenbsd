// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `aio_cancel` and its LFS spelling.

use core::ffi::{c_int, c_void};

use super::aio_read::engine;

/// `aio_cancel`: cancel queued requests on `fd`, or the one named control block.
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_cancel(fd: c_int, aiocbp: *mut c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::cancel(fd, aiocbp) }
}

/// `aio_cancel64` (off_t is 64-bit on every supported architecture, so it shares the record).
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_cancel64(fd: c_int, aiocbp: *mut c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::cancel(fd, aiocbp) }
}
