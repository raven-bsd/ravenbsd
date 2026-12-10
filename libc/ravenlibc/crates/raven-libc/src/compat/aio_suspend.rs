// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `aio_suspend` and its LFS spelling.

use core::ffi::{c_int, c_void};

use raven_libc_abi::structs::Timespec;

use super::aio_read::engine;

/// `aio_suspend`.
///
/// # Safety
/// `list` is NULL or points to `nent` caller-owned block pointers; `timeout` is NULL or readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_suspend(
    list: *const *const c_void,
    nent: c_int,
    timeout: *const Timespec,
) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::suspend(list, nent, timeout) }
}

/// `aio_suspend64` (off_t is 64-bit on every supported architecture, so it shares the record).
///
/// # Safety
/// `list` is NULL or points to `nent` caller-owned block pointers; `timeout` is NULL or readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aio_suspend64(
    list: *const *const c_void,
    nent: c_int,
    timeout: *const Timespec,
) -> c_int {
    // SAFETY: the caller's pointer contract is the function's `# Safety` contract.
    unsafe { engine::suspend(list, nent, timeout) }
}
