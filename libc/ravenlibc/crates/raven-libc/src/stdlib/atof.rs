// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `atof(3)` and `strtod(3)`.
//!
//! The conversion engine is `raven-libc-dtoa`; this file only owns the C string and `endptr`
//! contract and the `ERANGE`/`ENOMEM` errno mapping.
//!
//! The x86-64 target uses the `x86_64-unknown-none` LLVM base, whose default float ABI is
//! soft-float. A C caller on Raven uses the SysV hard-float ABI, so a `double` return must be
//! declared `extern "sysv64"` on x86-64; otherwise the value is returned in `rax` and the C
//! caller reads a stale `xmm0` (the observed `strtod("42") == 0`). The other architectures keep
//! the platform C ABI.

use core::ffi::{c_char, c_double, c_int};

use raven_libc_dtoa::{C_NUMERIC, DtoaCtx, RangeFlags, Rounding, strtod as dtoa_strtod};

/// The C `strtod` body, independent of the language ABI of its wrapper.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable.
unsafe fn strtod_impl(s: *const c_char, endptr: *mut *mut c_char) -> c_double {
    // SAFETY: the caller's string contract.
    let bytes = unsafe { crate::ffi::cstr::slice(s) };
    let mut context = DtoaCtx::new();
    match dtoa_strtod(&mut context, bytes, &C_NUMERIC, Rounding::Nearest) {
        Ok(parsed) => {
            if !endptr.is_null() {
                // SAFETY: the caller grants a writable pointer slot; `consumed <= bytes.len()`.
                unsafe { *endptr = s.add(parsed.consumed).cast_mut() };
            }
            if parsed.range.contains(RangeFlags::OVERFLOW)
                || parsed.range.contains(RangeFlags::UNDERFLOW)
            {
                crate::ffi::errno::set_raw(c_int::from(raven_libc_abi::errno::ERANGE));
            }
            parsed.value
        }
        Err(_) => {
            crate::ffi::errno::set_raw(c_int::from(raven_libc_abi::errno::ENOMEM));
            if !endptr.is_null() {
                // SAFETY: as above; no conversion consumed input.
                unsafe { *endptr = s.cast_mut() };
            }
            0.0
        }
    }
}

/// `atof`: `strtod(s, NULL)`.
///
/// # Safety
/// `s` is a NUL-terminated string.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub unsafe extern "sysv64" fn atof(s: *const c_char) -> c_double {
    // SAFETY: as `strtod`.
    unsafe { strtod_impl(s, core::ptr::null_mut()) }
}

/// `atof`: `strtod(s, NULL)`.
///
/// # Safety
/// `s` is a NUL-terminated string.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn atof(s: *const c_char) -> c_double {
    // SAFETY: as `strtod`.
    unsafe { strtod_impl(s, core::ptr::null_mut()) }
}

/// `strtod`: parse a decimal/hex/inf/nan string and write the end pointer.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub unsafe extern "sysv64" fn strtod(
    s: *const c_char,
    endptr: *mut *mut c_char,
) -> c_double {
    // SAFETY: the caller's string contract.
    unsafe { strtod_impl(s, endptr) }
}

/// `strtod`: parse a decimal/hex/inf/nan string and write the end pointer.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtod(s: *const c_char, endptr: *mut *mut c_char) -> c_double {
    // SAFETY: the caller's string contract.
    unsafe { strtod_impl(s, endptr) }
}
