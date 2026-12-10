// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `aio_return` and its LFS spelling.

use core::ffi::c_void;

use super::aio_read::engine;

/// `aio_return`: the completion value (`-1` after a failure or cancellation).
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_return(aiocbp: *mut c_void) -> isize {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::value(aiocbp) }
}

/// `aio_return64` (off_t is 64-bit on every supported architecture, so it shares the record).
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_return64(aiocbp: *mut c_void) -> isize {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::value(aiocbp) }
}
