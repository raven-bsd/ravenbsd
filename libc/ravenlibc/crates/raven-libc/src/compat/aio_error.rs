// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `aio_error` and its LFS spelling.

use core::ffi::{c_int, c_void};

use super::aio_read::engine;

/// `aio_error`: `EINPROGRESS` while pending, then `0` or the completion error.
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_error(aiocbp: *const c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::error(aiocbp) }
}

/// `aio_error64` (off_t is 64-bit on every supported architecture, so it shares the record).
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_error64(aiocbp: *const c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::error(aiocbp) }
}
