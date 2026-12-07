// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `closelog` from `<syslog.h>`.

use core::sync::atomic::Ordering;

use super::{IDENT, OPTION};

/// `closelog`.
#[unsafe(no_mangle)]
pub extern "C" fn closelog() {
    // SAFETY: single-threaded access.
    let cell = unsafe { &mut *IDENT.0.get() };
    cell.clear();
    OPTION.store(0, Ordering::Relaxed);
}

/// `closelog_r`: reset the caller's `struct syslog_data`.
///
/// # Safety
/// `data` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn closelog_r(data: *mut super::SyslogData) {
    if data.is_null() {
        return;
    }
    // SAFETY: the caller's writable syslog_data.
    super::close_r(unsafe { &mut *data });
}
