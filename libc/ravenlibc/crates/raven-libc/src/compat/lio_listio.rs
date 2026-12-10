// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `lio_listio` and its LFS spelling.
//!
//! FreeBSD `sys/kern/vfs_aio.c::kern_lio_listio` validates the mode and count, queues every
//! non-null entry through the same AIO submission path and, for `LIO_WAIT`, waits until every
//! queued entry finishes. The shared engine owns the jobs and their completion.

use core::ffi::{c_int, c_void};

use raven_libc_ipc::aio;

use super::aio_read::engine;
use super::fail;

/// `lio_listio`.
///
/// # Safety
/// `list` is NULL or points to `nent` caller-owned pointers; `sig` is NULL or readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lio_listio(
    mode: c_int,
    list: *const *mut c_void,
    nent: c_int,
    sig: *mut c_void,
) -> c_int {
    if let Err(error) = aio::validate_mode(mode) {
        return fail(error);
    }
    if let Err(error) = aio::validate_count(nent) {
        return fail(error);
    }
    // SAFETY: the caller's list and event pointers follow the function's `# Safety` contract.
    unsafe { engine::list(mode, list, nent, sig) }
}

/// `lio_listio64` (off_t is 64-bit on every supported architecture, so it shares the record).
///
/// # Safety
/// `list` is NULL or points to `nent` caller-owned pointers; `sig` is NULL or readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lio_listio64(
    mode: c_int,
    list: *const *mut c_void,
    nent: c_int,
    sig: *mut c_void,
) -> c_int {
    if let Err(error) = aio::validate_mode(mode) {
        return fail(error);
    }
    if let Err(error) = aio::validate_count(nent) {
        return fail(error);
    }
    // SAFETY: the caller's list and event pointers follow the function's `# Safety` contract.
    unsafe { engine::list(mode, list, nent, sig) }
}
