// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `openlog` from `<syslog.h>`.

use core::ffi::{c_char, c_int};
use core::sync::atomic::Ordering;

use super::{FACILITY, IDENT, OPTION};

/// `openlog`.
///
/// # Safety
/// `ident` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn openlog(
    ident_ptr: *const c_char,
    option_value: c_int,
    facility_value: c_int,
) {
    if !ident_ptr.is_null() {
        // SAFETY: the caller's C string contract.
        let bytes = unsafe { crate::ffi::cstr::slice(ident_ptr) };
        // SAFETY: single-threaded access.
        let cell = unsafe { &mut *IDENT.0.get() };
        cell.clear();
        cell.extend_from_slice(bytes);
    }
    OPTION.store(option_value, Ordering::Relaxed);
    FACILITY.store(facility_value, Ordering::Relaxed);
}

/// `openlog_r`: initialise the caller's reentrant syslog state.
///
/// NetBSD `lib/libc/gen/xsyslog.c` sets the tag, the option bits and, when the
/// value is a facility, the default facility, then marks the state opened. The
/// `LOG_NDELAY` socket connect has no counterpart because the base has no
/// `/dev/log`; the sink is the shared standard-error writer.
///
/// # Safety
/// `ident_ptr` is NULL or NUL terminated; `data` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn openlog_r(
    ident_ptr: *const c_char,
    option_value: c_int,
    facility_value: c_int,
    data: *mut super::SyslogData,
) {
    if data.is_null() {
        return;
    }
    // SAFETY: the caller's writable syslog_data.
    let data = unsafe { &mut *data };
    if !ident_ptr.is_null() {
        data.log_tag = ident_ptr;
    }
    data.log_stat = option_value;
    if facility_value != 0 && (facility_value & !super::LOG_FACMASK) == 0 {
        data.log_fac = facility_value;
    }
    data.log_opened = 1;
}
