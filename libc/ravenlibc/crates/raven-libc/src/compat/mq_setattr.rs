// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mq_setattr`: replace the descriptor flags and report the previous attribute.

use core::ffi::{c_int, c_void};

use super::__raven_va_mq_open::state;
use super::__raven_va_mq_open::{checked_queue, platform_fail, read_attr, write_attr};

/// `mq_setattr`.
///
/// # Safety
/// `attr` is NULL or readable; `old` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_setattr(mqd: c_int, attr: *const c_void, old: *mut c_void) -> c_int {
    let description = match checked_queue(mqd) {
        Ok(description) => description,
        Err(error) => return platform_fail(error),
    };
    let input = if attr.is_null() {
        None
    } else {
        // SAFETY: the caller supplied a readable `struct mq_attr`.
        Some(unsafe { read_attr(attr) })
    };
    match state::setattr(crate::ffi::platform::global(), &description, input) {
        Ok(previous) => {
            if !old.is_null() {
                // SAFETY: the caller supplied a writable `struct mq_attr`.
                unsafe { write_attr(old, previous) };
            }
            0
        }
        Err(error) => platform_fail(error),
    }
}
