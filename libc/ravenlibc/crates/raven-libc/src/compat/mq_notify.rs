// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mq_notify`: validate the descriptor. Signal notification is not part of S965, so a
//! non-null registration is an honest `ENOSYS` and the null deregistration request succeeds.

use core::ffi::{c_int, c_void};

use raven_libc_abi::errno::Errno;

use super::__raven_va_mq_open::{checked_queue, platform_fail};
use super::fail;

/// `mq_notify`.
///
/// # Safety
/// `notification` is NULL or points to a readable `struct sigevent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_notify(mqd: c_int, notification: *const c_void) -> c_int {
    if let Err(error) = checked_queue(mqd) {
        return platform_fail(error);
    }
    if notification.is_null() {
        0
    } else {
        fail(Errno::from_generated(raven_libc_abi::errno::ENOSYS))
    }
}
