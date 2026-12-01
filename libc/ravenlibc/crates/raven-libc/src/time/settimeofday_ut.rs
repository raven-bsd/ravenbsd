// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `settimeofday` conversion tests: the wrapper validates the C `timeval` before it reaches the
//! clock write. The clock write itself is covered by the `clock_settime` tests.

use super::*;

#[test]
fn a_null_timeval_is_efault() {
    // SAFETY: the NULL pointer is the documented EFAULT probe; the wrapper checks it first.
    let result = unsafe { settimeofday(core::ptr::null(), core::ptr::null()) };
    assert_eq!(result, -1);
    assert_eq!(
        crate::ffi::errno::get(),
        i32::from(raven_libc_abi::errno::EFAULT)
    );
}

#[test]
fn a_microsecond_out_of_range_is_einval() {
    let value = Timeval {
        tv_sec: 1_000,
        tv_usec: 1_000_000,
    };
    // SAFETY: `value` is a live, readable struct timeval.
    let result = unsafe { settimeofday((&raw const value).cast(), core::ptr::null()) };
    assert_eq!(result, -1);
    assert_eq!(
        crate::ffi::errno::get(),
        i32::from(raven_libc_abi::errno::EINVAL)
    );
}
