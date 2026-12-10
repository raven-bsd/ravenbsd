// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `auth_timeok` C-ABI export (FreeBSD `lib/libutil/login_ok.c`).

use core::ffi::{c_int, c_void};

use raven_libc_abi::structs::Tm as AbiTm;

unsafe extern "C" {
    /// The shipped local-time conversion, backed by Raven's TZ cache.
    fn localtime_r(timep: *const i64, result: *mut AbiTm) -> *mut AbiTm;
}

/// `auth_timeok`.
///
/// # Safety
/// `class` is NULL or a handle from `login_getclass`/`login_getpwclass`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn auth_timeok(class: *mut c_void, when: i64) -> c_int {
    // SAFETY: the caller's class handle.
    let Some(class) = (unsafe { super::login_cap_state::class(class) }) else {
        return super::login_cap_state::ALLOW;
    };
    if when == 0 || when == -1 {
        return super::login_cap_state::ALLOW;
    }
    let mut local = AbiTm::ZERO;
    // SAFETY: `local` is a writable `struct tm`; `localtime_r` fills it and returns it.
    let converted = unsafe { localtime_r(&when, &mut local) };
    if converted.is_null() {
        return super::login_cap_state::ALLOW;
    }
    c_int::from(class.auth_timeok_tm(local.tm_wday, local.tm_hour, local.tm_min, local.tm_sec))
}

#[cfg(test)]
#[path = "auth_timeok_ut.rs"]
mod tests;
