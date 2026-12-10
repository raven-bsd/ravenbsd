// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `aio_write` and its LFS spelling.

use core::ffi::{c_int, c_void};

use raven_libc_ipc::aio;

use super::aio_read::engine;

/// `aio_write`.
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`; the block and its buffer
/// stay valid until the caller observes completion.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_write(aiocbp: *mut c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::submit(aiocbp, aio::LIO_WRITE) }
}

/// `aio_write64` (off_t is 64-bit on every supported architecture, so it shares the record).
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`; the block and its buffer
/// stay valid until the caller observes completion.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_write64(aiocbp: *mut c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::submit(aiocbp, aio::LIO_WRITE) }
}
