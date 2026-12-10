// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mq_unlink`: remove the queue name; open descriptions keep working.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::Errno;

use super::__raven_va_mq_open::{platform_fail, state};
use super::fail;

/// `mq_unlink`.
///
/// # Safety
/// `name` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mq_unlink(name: *const c_char) -> c_int {
    if name.is_null() {
        return fail(Errno::from_generated(raven_libc_abi::errno::EINVAL));
    }
    // SAFETY: the caller supplies a NUL-terminated name.
    let bytes = unsafe { crate::ffi::cstr::slice(name) };
    match state::unlink(crate::ffi::platform::global(), bytes) {
        Ok(()) => 0,
        Err(error) => platform_fail(error),
    }
}
