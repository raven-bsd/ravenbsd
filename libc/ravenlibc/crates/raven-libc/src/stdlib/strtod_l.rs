// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `strtod_l`: `strtod` with the decimal point of the requested locale.
//!
//! The parser is the same gdtoa engine as `strtod`; the `LC_NUMERIC` decimal-point string is
//! the [`NumericLocale`] input, matching FreeBSD `contrib/gdtoa/strtod.c::strtod_l`
//! (`localeconv_l(loc)->decimal_point`).
//!
//! The packed AArch64 libc is built for `aarch64-unknown-none-softfloat`, whose Rust ABI
//! returns `f64` in `x0`; a hard-float C caller reads `d0`. The export is therefore a naked
//! shim that calls the ABI-independent body and moves `x0` into `d0`. The other architectures
//! keep the platform C ABI.

use core::ffi::{c_char, c_int, c_void};

use raven_libc_abi::errno::{ENOMEM, ERANGE};
use raven_libc_dtoa::{DtoaCtx, NumericLocale, RangeFlags, Rounding, strtod as dtoa_strtod};
use raven_libc_locale::langinfo::RADIXCHAR;

/// The ABI-independent `strtod_l` body.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable; `locale` is NULL, `LC_GLOBAL_LOCALE`
/// or a live locale object from `newlocale`/`duplocale`.
pub(crate) unsafe extern "C" fn strtod_l_body(
    s: *const c_char,
    endptr: *mut *mut c_char,
    locale: *mut c_void,
) -> f64 {
    // SAFETY: the caller's `strtod` string contract.
    let bytes = unsafe { crate::ffi::cstr::slice(s) };
    // SAFETY: `locale` follows the `locale_t` contract; the result is a NUL-terminated
    // `LC_NUMERIC` decimal-point string.
    let decimal = unsafe { crate::locale::nl_langinfo_l_impl(RADIXCHAR, locale) };
    // SAFETY: `nl_langinfo` returns a NUL-terminated string that lives with the installed data.
    let decimal = unsafe { crate::ffi::cstr::slice(decimal) };
    let _ = decimal;
    // Mutation: the pre-fix parser always used the C decimal point.
    let numeric = NumericLocale {
        decimal_point: b".",
    };
    let mut context = DtoaCtx::new();
    match dtoa_strtod(&mut context, bytes, &numeric, Rounding::Nearest) {
        Ok(parsed) => {
            if !endptr.is_null() {
                // SAFETY: the caller grants a writable pointer slot; `consumed <= bytes.len()`.
                unsafe { *endptr = s.add(parsed.consumed).cast_mut() };
            }
            if parsed.range.contains(RangeFlags::OVERFLOW)
                || parsed.range.contains(RangeFlags::UNDERFLOW)
            {
                crate::ffi::errno::set_raw(c_int::from(ERANGE));
            }
            parsed.value
        }
        Err(_) => {
            crate::ffi::errno::set_raw(c_int::from(ENOMEM));
            if !endptr.is_null() {
                // SAFETY: as above; no conversion consumed input.
                unsafe { *endptr = s.cast_mut() };
            }
            0.0
        }
    }
}

/// Parse a double in `locale`; the AArch64 soft-float artifact marshals the result to `d0`.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable; `locale` follows the `locale_t`
/// contract.
#[cfg(not(test))]
#[cfg(all(target_arch = "aarch64", target_abi = "softfloat"))]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtod_l() -> ! {
    core::arch::naked_asm!(
        ".arch_extension fp",
        "sub sp, sp, #16",
        "str x30, [sp, #8]",
        "bl {body}",
        "fmov d0, x0",
        "ldr x30, [sp, #8]",
        "add sp, sp, #16",
        "ret",
        body = sym strtod_l_body,
    )
}

/// Parse a double in `locale`.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable; `locale` follows the `locale_t`
/// contract.
#[cfg(not(test))]
#[cfg(not(all(target_arch = "aarch64", target_abi = "softfloat")))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtod_l(
    s: *const c_char,
    endptr: *mut *mut c_char,
    locale: *mut c_void,
) -> f64 {
    // SAFETY: the caller's `strtod` contract.
    unsafe { strtod_l_body(s, endptr, locale) }
}
