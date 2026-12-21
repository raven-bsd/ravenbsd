// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
// RavenBSD: the `timezone_t` API (`tzalloc`, `tzfree`, `localtime_rz` and `mktime_z`) is the
// BSD API of netbsd:lib/libc/time/localtime.c @
// 36eddebcc36cb0775aa2962005b9c05419a6ff01 (`tzalloc` line 2112, `tzfree` line 2139,
// `localtime_rz` line 2299, `mktime_z` line 3080). The donor file is in the public domain.
//!
//! `<time.h>` exports over `raven-libc-time` and the platform's `TimeSys` seam.
//!
//! The TZ environment hand-over, the `TzCache` and the data symbols live in [`zone`]; this
//! pass binds the zone-capable functions and the platform clocks. `gmtime`/`localtime` share
//! the C89 static result cell (single-threaded until C57's thread support lands). The
//! `timezone_t` handles are a separate export group: each handle owns one loaded zone, so
//! several zones can be used at once without touching the process cache.

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_longlong, c_void};
use core::ptr;

use raven_libc_abi::errno::{EINVAL, Errno};
use raven_libc_abi::structs::Tm as AbiTm;
use raven_libc_time::tz::convert;
use raven_libc_time::tz::{Tm, TzError, TzState, load_zone, mktime as tz_mktime, tzif};

use crate::ffi::platform;
use crate::time::sys::ShellTime;

pub(crate) mod sys;
pub(crate) mod zone;

struct StaticTm(UnsafeCell<AbiTm>);

// SAFETY: the shell is single-threaded until C57; the C89 result object is overwritten by the
// next `gmtime`/`localtime` call, as the C contract allows. C57 replaces this cell with TLS.
unsafe impl Sync for StaticTm {}

static STATIC_TM: StaticTm = StaticTm(UnsafeCell::new(AbiTm::ZERO));

fn static_tm(converted: &raven_libc_time::Tm) -> *mut AbiTm {
    static_tm_zone(converted, zone::gmt_pointer())
}

fn static_tm_zone(converted: &raven_libc_time::Tm, zone_pointer: *mut c_char) -> *mut AbiTm {
    let target = STATIC_TM.0.get();
    // SAFETY: no other reference is live for the duration of this call (single-threaded); the
    // cell is only written by the next conversion.
    unsafe {
        let value = &mut *target;
        fill_abi_tm_zone(value, converted, zone_pointer);
        value
    }
}

fn fill_abi_tm(out: &mut AbiTm, tm: &raven_libc_time::Tm) {
    fill_abi_tm_zone(out, tm, zone::gmt_pointer());
}

fn fill_abi_tm_zone(out: &mut AbiTm, tm: &raven_libc_time::Tm, zone_pointer: *mut c_char) {
    out.tm_sec = tm.tm_sec;
    out.tm_min = tm.tm_min;
    out.tm_hour = tm.tm_hour;
    out.tm_mday = tm.tm_mday;
    out.tm_mon = tm.tm_mon;
    out.tm_year = tm.tm_year;
    out.tm_wday = tm.tm_wday;
    out.tm_yday = tm.tm_yday;
    out.tm_isdst = tm.tm_isdst;
    out.tm_gmtoff = tm.tm_gmtoff;
    out.tm_zone = zone_pointer.cast::<c_void>();
}

fn read_abi_tm(src: &AbiTm) -> raven_libc_time::Tm {
    raven_libc_time::Tm {
        tm_sec: src.tm_sec,
        tm_min: src.tm_min,
        tm_hour: src.tm_hour,
        tm_mday: src.tm_mday,
        tm_mon: src.tm_mon,
        tm_year: src.tm_year,
        tm_wday: src.tm_wday,
        tm_yday: src.tm_yday,
        tm_isdst: src.tm_isdst,
        tm_gmtoff: src.tm_gmtoff,
        tm_zone: raven_libc_time::tz::NO_ZONE,
    }
}

/// An allocated `timezone_t`: one zone loaded by `tzalloc`.
///
/// This is the donor's `struct state` (`<time.h>` spells the opaque handle
/// `struct __state *`). It owns its abbreviations, so a `tm_zone` pointer
/// returned by [`localtime_rz`] stays valid until [`tzfree`].
pub struct TzHandle {
    state: TzState,
}

/// The donor's `zoneinit` load for `tzalloc`.
///
/// `None` is a NULL zone name: the donor's `tzload` falls back to `TZDEFAULT`
/// (`/etc/localtime`), not to `TZ`; a caller that wants the `TZ` zone passes
/// `getenv("TZ")`, as the `tzset(3)` example does. `Some(b"")` is UTC, the
/// donor's fast `zoneinit` path.
fn load_state(name: Option<&[u8]>) -> Result<TzState, TzError> {
    match name {
        None => tzif::tzload(&ShellTime, None, tzif::TZLOAD_TZSTRING),
        Some(value) => load_zone(&ShellTime, value),
    }
}

/// The `tm_zone` pointer into a handle's own abbreviation storage.
fn handle_abbreviation(handle: &TzHandle, tm: &Tm) -> *mut c_char {
    let start = usize::from(tm.tm_zone.0);
    match handle.state.chars.get(start..) {
        Some(rest) if !rest.is_empty() => rest.as_ptr().cast_mut().cast::<c_char>(),
        // Defensive: every loaded state keeps its abbreviations NUL-terminated in `chars`.
        _ => zone::gmt_pointer(),
    }
}

/// `tzalloc`.
///
/// # Safety
/// `name` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tzalloc(name: *const c_char) -> *mut TzHandle {
    let requested = if name.is_null() {
        None
    } else {
        // SAFETY: the caller passes a NUL-terminated string.
        Some(unsafe { CStr::from_ptr(name) }.to_bytes())
    };
    let state = match load_state(requested) {
        Ok(state) => state,
        Err(error) => {
            crate::ffi::errno::set(error.errno());
            return ptr::null_mut();
        }
    };
    let pointer =
        crate::malloc::heap::api().malloc(core::mem::size_of::<TzHandle>()) as *mut TzHandle;
    if pointer.is_null() {
        // The allocator sets `ENOMEM`, as the donor's `malloc` path does.
        return ptr::null_mut();
    }
    // SAFETY: the allocator returned a writable block of at least `size_of::<TzHandle>()`.
    unsafe { pointer.write(TzHandle { state }) };
    pointer
}

/// `tzfree`.
///
/// # Safety
/// `handle` is NULL or a live handle from [`tzalloc`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tzfree(handle: *mut TzHandle) {
    if handle.is_null() {
        return;
    }
    // POSIX.1-2024 makes `free` preserve `errno`; the donor takes the same branch.
    let saved = crate::ffi::errno::get();
    // SAFETY: the caller's live handle; the zone state and its strings drop here.
    unsafe {
        ptr::drop_in_place(handle);
        crate::malloc::heap::api().free(handle as usize);
    }
    crate::ffi::errno::set_raw(saved);
}

/// `localtime_rz`.
///
/// # Safety
/// `timep` is readable, `tmp` is writable, and `handle` is NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn localtime_rz(
    handle: *mut TzHandle,
    timep: *const c_longlong,
    tmp: *mut AbiTm,
) -> *mut AbiTm {
    if timep.is_null() || tmp.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the caller's contract.
    let seconds = unsafe { *timep };
    // SAFETY: the caller passes a live handle or NULL; NULL means UTC, the donor's
    // `localsub` `gmtsub` path.
    let handle = unsafe { handle.as_ref() };
    let converted = match handle {
        None => convert::gmtime_r(seconds),
        Some(handle) => convert::localtime_r(&handle.state, seconds),
    };
    match (converted, handle) {
        (Ok(tm), Some(handle)) => {
            let zone_pointer = handle_abbreviation(handle, &tm);
            // SAFETY: `tmp` is writable.
            unsafe { fill_abi_tm_zone(&mut *tmp, &tm, zone_pointer) };
            tmp
        }
        (Ok(tm), None) => {
            // SAFETY: `tmp` is writable.
            unsafe { fill_abi_tm(&mut *tmp, &tm) };
            tmp
        }
        (Err(error), _) => {
            crate::ffi::errno::set(error);
            ptr::null_mut()
        }
    }
}

/// `mktime_z`.
///
/// # Safety
/// `tm` is readable and writable, and `handle` is NULL or a live handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mktime_z(handle: *mut TzHandle, tm: *mut AbiTm) -> c_longlong {
    if tm.is_null() {
        // The donor's `time1` reports a NULL `tm` as `EINVAL`.
        crate::ffi::errno::set(Errno(EINVAL as u16));
        return -1;
    }
    // SAFETY: the caller's contract.
    let source = unsafe { &mut *tm };
    let mut value = read_abi_tm(source);
    // The donor's `time1` normalises a `tm_isdst` above one.
    if value.tm_isdst > 1 {
        value.tm_isdst = 1;
    }
    // SAFETY: the caller passes a live handle or NULL; NULL is the donor's `gmtsub` path.
    let handle = unsafe { handle.as_ref() };
    let result = match handle {
        None => tz_mktime::timegm(&mut value),
        Some(handle) => tz_mktime::mktime(&handle.state, &mut value),
    };
    match (result, handle) {
        (Ok(seconds), Some(handle)) => {
            let zone_pointer = handle_abbreviation(handle, &value);
            fill_abi_tm_zone(source, &value, zone_pointer);
            seconds
        }
        (Ok(seconds), None) => {
            fill_abi_tm(source, &value);
            seconds
        }
        (Err(error), _) => {
            crate::ffi::errno::set(error);
            -1
        }
    }
}

mod adjfreq;
pub(crate) mod alarm;
mod asctime;
mod asctime_r;
mod clock_getcpuclockid;
mod clock_nanosleep;
mod clock_settime;
mod daylight;
mod futimes;
pub(crate) use futimes::timespecs;
mod futimesat;
mod getdate;
mod localtime;
mod nanosleep;
mod setitimer;
mod settimeofday;
mod strftime;
mod strftime_z;
mod timelocal;
mod timer_create;
mod timer_getoverrun;
mod timer_registry;
mod timezone;
mod tzname;
mod tzset;
#[path = "time.rs"]
mod wall_time;
mod wcsftime_l;
