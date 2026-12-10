// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `aio_fsync` and its LFS spelling.

use core::ffi::{c_int, c_void};

use super::aio_read::engine;

/// `aio_fsync`: queue an `O_SYNC` or `O_DSYNC` flush of the block's descriptor.
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`; the block stays valid until
/// the caller observes completion.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_fsync(operation: c_int, aiocbp: *mut c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::submit_fsync(aiocbp, operation) }
}

/// `aio_fsync64` (off_t is 64-bit on every supported architecture, so it shares the record).
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`; the block stays valid until
/// the caller observes completion.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_fsync64(operation: c_int, aiocbp: *mut c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::submit_fsync(aiocbp, operation) }
}
