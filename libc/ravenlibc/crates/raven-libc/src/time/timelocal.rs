// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `timelocal(3)`: the obsolescent local-time form of `mktime`.
//!
//! Transpiled from NetBSD `lib/libc/time/localtime.c`
//! (`netbsd=36eddebcc36cb0775aa2962005b9c05419a6ff01`), the `timelocal`
//! definition under `STD_INSPIRED`: set `tm_isdst` to -1 so the zone rules
//! decide DST, then return `mktime(tm)`. The donor file is public domain.

use core::ffi::c_longlong;

use raven_libc_abi::structs::Tm as AbiTm;

/// `timelocal`: `mktime` with the DST flag left to the zone rules.
///
/// # Safety
/// `tm` is NULL or readable and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn timelocal(tm: *mut AbiTm) -> c_longlong {
    if !tm.is_null() {
        // SAFETY: the C contract says `tm` is readable and writable.
        unsafe { (*tm).tm_isdst = -1 };
    }
    // SAFETY: as above; `mktime` owns the NULL check.
    unsafe { super::localtime::mktime(tm) }
}
