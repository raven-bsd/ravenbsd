// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `aio_read` and its LFS spelling, plus the shared AIO engine module declaration.
//!
//! The request is queued on a detached worker; completion is visible through `aio_error` /
//! `aio_return` and wakes an `aio_suspend` waiter through the process-wide completion futex.

use core::ffi::{c_int, c_void};

use raven_libc_ipc::aio;

#[path = "aio_engine.rs"]
pub(crate) mod engine;

/// `aio_read`.
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`; the block and its buffer
/// stay valid until the caller observes completion.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_read(aiocbp: *mut c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::submit(aiocbp, aio::LIO_READ) }
}

/// `aio_read64` (off_t is 64-bit on every supported architecture, so it shares the record).
///
/// # Safety
/// `aiocbp` is NULL or points to a live caller-owned `struct aiocb`; the block and its buffer
/// stay valid until the caller observes completion.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_read64(aiocbp: *mut c_void) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::submit(aiocbp, aio::LIO_READ) }
}
