// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `strtod_l`: the C-locale `strtod`; the locale handle is accepted and ignored.
//!
//! Raven has one numeric locale: the C locale used by `atof`/`strtod` and the dtoa crate.
//! The `_l` form therefore parses with the same C data, exactly as `strcoll_l` accepts and
//! ignores its handle. A locale-aware numeric conversion is a later locale batch.
//!
//! The packed AArch64 libc is built for `aarch64-unknown-none-softfloat`, whose Rust ABI
//! returns `f64` in `x0`; a hard-float C caller reads `d0`. The export is therefore a naked
//! shim that calls the ABI-independent body and moves `x0` into `d0`. The other architectures
//! keep the platform C ABI.

use core::ffi::{c_char, c_void};

/// The ABI-independent `strtod_l` body.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable.
unsafe extern "C" fn strtod_l_body(s: *const c_char, endptr: *mut *mut c_char) -> f64 {
    // SAFETY: the caller's `strtod` contract.
    unsafe { crate::stdlib::atof::strtod_c(s, endptr) }
}

/// Parse a double in the C locale; the AArch64 soft-float artifact marshals the result to `d0`.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable; `_locale` is ignored.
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

/// Parse a double in the C locale.
///
/// # Safety
/// `s` is NUL-terminated; `endptr` is NULL or writable; `_locale` is ignored.
#[cfg(not(all(target_arch = "aarch64", target_abi = "softfloat")))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtod_l(
    s: *const c_char,
    endptr: *mut *mut c_char,
    _locale: *mut c_void,
) -> f64 {
    // SAFETY: the caller's `strtod` contract.
    unsafe { strtod_l_body(s, endptr) }
}
