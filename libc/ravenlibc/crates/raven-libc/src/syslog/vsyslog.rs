// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `vsyslog`, the `syslog` trampoline target.

use core::ffi::{c_char, c_int};

use crate::stdio::va::List;

use super::SyslogData;

/// `vsyslog`.
///
/// # Safety
/// `format` is NUL terminated; `list` was built by the `syslog` trampoline.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsyslog(priority: c_int, format: *const c_char, list: *mut List) {
    // SAFETY: forwarded caller/trampoline contract.
    unsafe { super::emit(priority, format, list) }
}

/// `vsyslog_r`: the reentrant form over the caller's `struct syslog_data`.
///
/// # Safety
/// `data` is NULL or readable; `format` is NUL terminated; `list` was built by the trampoline.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsyslog_r(
    priority: c_int,
    data: *mut SyslogData,
    format: *const c_char,
    list: *mut List,
) {
    // SAFETY: forwarded caller/trampoline contract.
    unsafe { super::emit_r(priority, data, format, list) }
}
