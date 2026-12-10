// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mq_getattr`: report the queue geometry, current count and descriptor flags.

use core::ffi::{c_int, c_void};

use raven_libc_abi::errno::Errno;

use super::__raven_va_mq_open::state;
use super::__raven_va_mq_open::{checked_queue, platform_fail, write_attr};
use super::fail;

/// `mq_getattr`.
///
/// # Safety
/// `attr` is NULL or points to a writable `struct mq_attr`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_getattr(mqd: c_int, attr: *mut c_void) -> c_int {
    if attr.is_null() {
        return fail(Errno::from_generated(raven_libc_abi::errno::EFAULT));
    }
    let description = match checked_queue(mqd) {
        Ok(description) => description,
        Err(error) => return platform_fail(error),
    };
    match state::getattr(crate::ffi::platform::global(), &description) {
        Ok(value) => {
            // SAFETY: the caller supplied a writable `struct mq_attr`.
            unsafe { write_attr(attr, value) };
            0
        }
        Err(error) => platform_fail(error),
    }
}
