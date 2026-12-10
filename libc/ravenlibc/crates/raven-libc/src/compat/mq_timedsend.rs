// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mq_timedsend`: copy one caller message with an absolute realtime deadline.

use core::ffi::{c_char, c_int, c_void};

use raven_libc_abi::errno::Errno;
use raven_libc_abi::fcntl::{O_ACCMODE, O_RDONLY};
use raven_libc_abi::structs::Timespec;
use raven_libc_ipc::mqueue;

use super::__raven_va_mq_open::state;
use super::__raven_va_mq_open::{checked_queue, platform_fail};
use super::fail;
use super::mq_notify::deliver;

/// `mq_timedsend`.
///
/// # Safety
/// `message` points to at least `length` readable bytes; `timeout` is NULL or readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_timedsend(
    mqd: c_int,
    message: *const c_char,
    length: usize,
    priority: u32,
    timeout: *const c_void,
) -> c_int {
    let description = match checked_queue(mqd) {
        Ok(description) => description,
        Err(error) => return platform_fail(error),
    };
    if description.access() & O_ACCMODE == O_RDONLY {
        return fail(Errno::from_generated(raven_libc_abi::errno::EBADF));
    }
    if let Err(error) = mqueue::validate_send(priority, length, description.msgsize()) {
        return fail(error);
    }
    let bytes: &[u8] = if length == 0 {
        &[]
    } else {
        if message.is_null() {
            return fail(Errno::from_generated(raven_libc_abi::errno::EFAULT));
        }
        // SAFETY: the caller supplies `length` readable bytes.
        unsafe { core::slice::from_raw_parts(message.cast::<u8>(), length) }
    };
    let deadline: Option<Timespec> = if timeout.is_null() {
        None
    } else {
        // SAFETY: the caller supplies a readable `struct timespec`.
        Some(unsafe { core::ptr::read_unaligned(timeout.cast::<Timespec>()) })
    };
    match state::send(
        crate::ffi::platform::global(),
        &description,
        bytes,
        priority,
        deadline.as_ref(),
    ) {
        Ok(notification) => {
            if let Some(notification) = notification {
                deliver(&notification);
            }
            0
        }
        Err(error) => platform_fail(error),
    }
}
