// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: derived from freebsd:lib/libc/sys/adjtime.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
// (clean-room wrapper of the BSD query/change contract; Raven has no clock-adjust primitive)
//!
//! `adjtime`: the BSD clock-offset contract. The Raven kernel has no clock
//! adjustment primitive, so a requested change reports `EPERM`; a query returns
//! the unadjusted zero offset.

use core::ffi::c_int;

use raven_libc_abi::errno::{EPERM, Errno};
use raven_libc_abi::structs::Timeval;

/// `adjtime(delta, olddelta)`.
///
/// # Safety
/// `delta` is NULL or readable; `olddelta` is NULL or writable `struct timeval`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adjtime(delta: *const Timeval, olddelta: *mut Timeval) -> c_int {
    if !olddelta.is_null() {
        // SAFETY: the caller supplies a writable `struct timeval`.
        unsafe {
            olddelta.write(Timeval {
                tv_sec: 0,
                tv_usec: 0,
            });
        }
    }
    if delta.is_null() {
        return 0;
    }
    crate::ffi::ret::int(Err(Errno(EPERM as u16)))
}

#[cfg(test)]
#[path = "adjtime_ut.rs"]
mod tests;
