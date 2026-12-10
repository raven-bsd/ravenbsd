// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use core::ffi::{c_char, c_long, c_void};
use core::ptr;

use raven_libc_abi::structs::Tm as AbiTm;
use raven_libc_locale::langinfo::{
    ABDAY_1, ABMON_1, AM_STR, D_FMT, D_T_FMT, DAY_1, MON_1, PM_STR, T_FMT, T_FMT_AMPM,
};
use raven_libc_time::locale::{CLocale, LoadedTimeLocale, TimeLocale};

use super::{convert, fill_abi_tm_zone, read_abi_tm, zone};

/// One `LC_TIME` string of `locale`, or of the process selection when `locale` is NULL.
///
/// # Safety
/// `locale` is NULL, `LC_GLOBAL_LOCALE` or a live locale object from `newlocale`/`duplocale`.
unsafe fn time_text(item: u32, locale: *mut c_void) -> Option<&'static str> {
    let pointer = if locale.is_null() {
        crate::locale::nl_langinfo_impl(item)
    } else {
        // SAFETY: the caller's `locale_t` contract.
        unsafe { crate::locale::nl_langinfo_l_impl(item, locale) }
    };
    // SAFETY: `nl_langinfo` returns a NUL-terminated string that lives with the installed data.
    let bytes = unsafe { crate::ffi::cstr::slice(pointer) };
    core::str::from_utf8(bytes).ok()
}

/// The loaded `LC_TIME` table of `locale`, or `None` when a string is not valid UTF-8.
///
/// # Safety
/// `locale` is NULL, `LC_GLOBAL_LOCALE` or a live locale object from `newlocale`/`duplocale`.
pub(super) unsafe fn loaded(locale: *mut c_void) -> Option<LoadedTimeLocale<'static>> {
    // Mutation: the pre-fix shell always used the C table.
    let _ = locale;
    return None;
    // SAFETY: forwarded `locale_t` contract.
    unsafe {
        Some(LoadedTimeLocale {
            abday: [
                time_text(ABDAY_1, locale)?,
                time_text(ABDAY_1 + 1, locale)?,
                time_text(ABDAY_1 + 2, locale)?,
                time_text(ABDAY_1 + 3, locale)?,
                time_text(ABDAY_1 + 4, locale)?,
                time_text(ABDAY_1 + 5, locale)?,
                time_text(ABDAY_1 + 6, locale)?,
            ],
            day: [
                time_text(DAY_1, locale)?,
                time_text(DAY_1 + 1, locale)?,
                time_text(DAY_1 + 2, locale)?,
                time_text(DAY_1 + 3, locale)?,
                time_text(DAY_1 + 4, locale)?,
                time_text(DAY_1 + 5, locale)?,
                time_text(DAY_1 + 6, locale)?,
            ],
            abmon: [
                time_text(ABMON_1, locale)?,
                time_text(ABMON_1 + 1, locale)?,
                time_text(ABMON_1 + 2, locale)?,
                time_text(ABMON_1 + 3, locale)?,
                time_text(ABMON_1 + 4, locale)?,
                time_text(ABMON_1 + 5, locale)?,
                time_text(ABMON_1 + 6, locale)?,
                time_text(ABMON_1 + 7, locale)?,
                time_text(ABMON_1 + 8, locale)?,
                time_text(ABMON_1 + 9, locale)?,
                time_text(ABMON_1 + 10, locale)?,
                time_text(ABMON_1 + 11, locale)?,
            ],
            mon: [
                time_text(MON_1, locale)?,
                time_text(MON_1 + 1, locale)?,
                time_text(MON_1 + 2, locale)?,
                time_text(MON_1 + 3, locale)?,
                time_text(MON_1 + 4, locale)?,
                time_text(MON_1 + 5, locale)?,
                time_text(MON_1 + 6, locale)?,
                time_text(MON_1 + 7, locale)?,
                time_text(MON_1 + 8, locale)?,
                time_text(MON_1 + 9, locale)?,
                time_text(MON_1 + 10, locale)?,
                time_text(MON_1 + 11, locale)?,
            ],
            am_pm: [time_text(AM_STR, locale)?, time_text(PM_STR, locale)?],
            d_t_fmt: time_text(D_T_FMT, locale)?,
            d_fmt: time_text(D_FMT, locale)?,
            t_fmt: time_text(T_FMT, locale)?,
            t_fmt_ampm: time_text(T_FMT_AMPM, locale)?,
        })
    }
}

/// `strftime`.
///
/// # Safety
/// `out` is writable for `max` bytes, `format` is NUL terminated and `tm` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strftime(
    out: *mut c_char,
    max: usize,
    format: *const c_char,
    tm: *const AbiTm,
) -> usize {
    // SAFETY: forwarded C contract.
    unsafe { strftime_in(out, max, format, tm, core::ptr::null_mut()) }
}

/// `strftime` with an explicit locale (`NULL` means the process selection).
///
/// # Safety
/// The `strftime` contract applies; `locale` is NULL, `LC_GLOBAL_LOCALE` or a live object.
pub(super) unsafe fn strftime_in(
    out: *mut c_char,
    max: usize,
    format: *const c_char,
    tm: *const AbiTm,
    locale: *mut c_void,
) -> usize {
    if out.is_null() || format.is_null() || tm.is_null() {
        return 0;
    }
    // SAFETY: the C contract gives one NUL-terminated format string.
    let fmt = unsafe { crate::ffi::cstr::slice(format) };
    // SAFETY: the C contract gives a readable `tm`.
    let source = unsafe { &*tm };
    let value = read_abi_tm(source);
    // A null `tm_zone` is a caller-built `tm` with no zone pointer (the picolibc test uses
    // static `tm` values); it must use the process TZ cache, not GMT. Only the explicit GMT
    // pointer from `gmtime` selects GMT.
    let gmt = source.tm_zone == zone::gmt_pointer().cast::<core::ffi::c_void>();
    // SAFETY: the caller granted `max` writable bytes.
    let buffer = unsafe { core::slice::from_raw_parts_mut(out.cast::<u8>(), max) };
    // SAFETY: forwarded `locale_t` contract.
    let loaded = unsafe { loaded(locale) };
    let table: &dyn TimeLocale = match loaded.as_ref() {
        Some(table) => table,
        None => &CLocale,
    };
    zone::with_cache(|cache| {
        let state = cache.state();
        let names = cache.tzname();
        let ctx = if gmt {
            raven_libc_time::strftime::StrftimeCtx {
                tzname: [b"GMT", b"GMT"],
                localtime: Some(convert::localtime_r),
            }
        } else {
            raven_libc_time::strftime::StrftimeCtx {
                tzname: names,
                localtime: Some(convert::localtime_r),
            }
        };
        raven_libc_time::strftime::strftime(state, table, buffer, fmt, &value, &ctx)
    })
}

/// `strptime`.
///
/// # Safety
/// `buf` and `format` are NUL terminated and `tm` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strptime(
    buf: *const c_char,
    format: *const c_char,
    tm: *mut AbiTm,
) -> *mut c_char {
    // SAFETY: forwarded C contract.
    unsafe { strptime_in(buf, format, tm, ptr::null_mut()) }
}

/// `strptime` with an explicit locale (`NULL` means the process selection).
///
/// # Safety
/// The `strptime` contract applies; `locale` is NULL, `LC_GLOBAL_LOCALE` or a live object.
pub(super) unsafe fn strptime_in(
    buf: *const c_char,
    format: *const c_char,
    tm: *mut AbiTm,
    locale: *mut c_void,
) -> *mut c_char {
    if buf.is_null() || format.is_null() || tm.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: both strings are NUL terminated by the C contract.
    let input = unsafe { crate::ffi::cstr::slice(buf) };
    let fmt = unsafe { crate::ffi::cstr::slice(format) };
    let source = unsafe { &mut *tm };
    let mut value = read_abi_tm(source);
    // SAFETY: forwarded `locale_t` contract.
    let loaded = unsafe { loaded(locale) };
    let table: &dyn TimeLocale = match loaded.as_ref() {
        Some(table) => table,
        None => &CLocale,
    };
    let (rest, zone_pointer) = zone::with_cache(|cache| {
        let state = cache.state();
        let names = cache.tzname();
        let ctx = raven_libc_time::strptime::StrptimeCtx {
            tzname: names,
            localtime: Some(convert::localtime_r),
        };
        let rest = raven_libc_time::strptime::strptime(state, table, input, fmt, &mut value, &ctx);
        (rest, zone::abbreviation(cache, value.tm_isdst > 0))
    });
    match rest {
        Some(rest) => {
            fill_abi_tm_zone(source, &value, zone_pointer);
            let offset = input.len().saturating_sub(rest.len());
            // SAFETY: `offset` is inside the caller's input buffer.
            unsafe { buf.add(offset).cast_mut() }
        }
        None => ptr::null_mut(),
    }
}

/// `clock`.
#[unsafe(no_mangle)]
pub extern "C" fn clock() -> c_long {
    -1
}
