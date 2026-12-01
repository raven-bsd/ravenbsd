// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// RavenBSD: `strftime_z` is the NetBSD tzcode companion of `tzalloc`/`localtime_rz`
// (netbsd:lib/libc/time/strftime.c @ 36eddebcc36cb0775aa2962005b9c05419a6ff01, line 184:
// it forwards to `strftime_lz` with the current locale; the donor file is public domain).

//! `strftime_z`: format a `tm` in an explicit `timezone_t`.

use core::ffi::c_char;

use raven_libc_abi::structs::Tm as AbiTm;
use raven_libc_time::locale::CLocale;
use raven_libc_time::strftime::StrftimeCtx;
use raven_libc_time::tz::NO_ZONE;

use super::{TzHandle, convert, load_state, read_abi_tm};

/// `strftime_z`.
///
/// # Safety
/// `handle` is NULL or a live handle, `out` is writable for `max` bytes, `format` is NUL
/// terminated and `tm` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strftime_z(
    handle: *mut TzHandle,
    out: *mut c_char,
    max: usize,
    format: *const c_char,
    tm: *const AbiTm,
) -> usize {
    if out.is_null() || format.is_null() || tm.is_null() {
        return 0;
    }
    // A NULL handle means UTC, the donor's `gmtsub` path.
    let fallback = if handle.is_null() {
        match load_state(Some(b"")) {
            Ok(state) => Some(state),
            Err(error) => {
                crate::ffi::errno::set(error.errno());
                return 0;
            }
        }
    } else {
        None
    };
    // SAFETY: the caller passes a live handle or NULL.
    let state = match unsafe { handle.as_ref() } {
        Some(handle) => &handle.state,
        None => match fallback.as_ref() {
            Some(state) => state,
            None => return 0,
        },
    };
    // SAFETY: the C contract gives one NUL-terminated format string and a readable `tm`.
    let fmt = unsafe { crate::ffi::cstr::slice(format) };
    // SAFETY: the C contract gives a readable `tm`.
    let value = read_abi_tm(unsafe { &*tm });
    let abbreviation = if value.tm_zone == NO_ZONE {
        &b""[..]
    } else {
        state.abbr(value.tm_zone)
    };
    let ctx = StrftimeCtx {
        tzname: [abbreviation, abbreviation],
        localtime: Some(convert::localtime_r),
    };
    // SAFETY: the caller granted `max` writable bytes.
    let buffer = unsafe { core::slice::from_raw_parts_mut(out.cast::<u8>(), max) };
    raven_libc_time::strftime::strftime(state, &CLocale, buffer, fmt, &value, &ctx)
}
