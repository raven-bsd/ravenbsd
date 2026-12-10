// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mq_timedreceive`: copy the highest-priority message with an absolute realtime deadline.

use core::ffi::{c_char, c_int, c_void};

use raven_libc_abi::errno::Errno;
use raven_libc_abi::fcntl::{O_ACCMODE, O_WRONLY};
use raven_libc_abi::structs::Timespec;
use raven_libc_ipc::mqueue;

use super::__raven_va_mq_open::state;
use super::__raven_va_mq_open::{checked_queue, platform_fail};
use super::fail;
use super::mq_notify::deliver;

/// `mq_timedreceive`.
///
/// # Safety
/// `message` points to at least `length` writable bytes; `priority` and `timeout` are NULL or
/// writable/readable as their direction requires.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_timedreceive(
    mqd: c_int,
    message: *mut c_char,
    length: usize,
    priority: *mut u32,
    timeout: *const c_void,
) -> isize {
    let description = match checked_queue(mqd) {
        Ok(description) => description,
        Err(error) => {
            let _ = platform_fail(error);
            return -1;
        }
    };
    if description.access() & O_ACCMODE == O_WRONLY {
        let _ = fail(Errno::from_generated(raven_libc_abi::errno::EBADF));
        return -1;
    }
    if let Err(error) = mqueue::validate_receive_length(length, description.msgsize()) {
        let _ = fail(error);
        return -1;
    }
    if message.is_null() {
        let _ = fail(Errno::from_generated(raven_libc_abi::errno::EFAULT));
        return -1;
    }
    let deadline: Option<Timespec> = if timeout.is_null() {
        None
    } else {
        // SAFETY: the caller supplies a readable `struct timespec`.
        Some(unsafe { core::ptr::read_unaligned(timeout.cast::<Timespec>()) })
    };
    // SAFETY: the caller supplies `length` writable bytes.
    let buffer = unsafe { core::slice::from_raw_parts_mut(message.cast::<u8>(), length) };
    match state::receive(
        crate::ffi::platform::global(),
        &description,
        buffer,
        deadline.as_ref(),
    ) {
        Ok((size, value, notification)) => {
            if let Some(notification) = notification {
                deliver(&notification);
            }
            if !priority.is_null() {
                // SAFETY: the caller supplies a writable `unsigned`.
                unsafe { *priority = value };
            }
            isize::try_from(size).unwrap_or(isize::MAX)
        }
        Err(error) => {
            let _ = platform_fail(error);
            -1
        }
    }
}
