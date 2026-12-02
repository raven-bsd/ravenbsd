// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

// The x86-64 target's default `extern "C"` calling convention for float parameters and
// returns does not match the C SysV hard-float ABI (the C caller passes `x` in `xmm0` and the
// exponent pointer in `rdi`; a soft-float callee reads `x` from `rdi` and writes the exponent
// through `rsi`). The decomposition exports are therefore declared `extern "sysv64"` on
// x86-64. The other architectures keep the platform C ABI.

unsafe fn frexp_impl(x: f64, exp: *mut i32) -> f64 {
    let (value, exponent) = raven_libc_m::frexp(x);
    if !exp.is_null() {
        // SAFETY: the C contract says `exp` is writable when non-NULL.
        unsafe { *exp = exponent };
    }
    value
}

unsafe fn frexpf_impl(x: f32, exp: *mut i32) -> f32 {
    let (value, exponent) = raven_libc_m::frexpf(x);
    if !exp.is_null() {
        // SAFETY: the C contract says `exp` is writable when non-NULL.
        unsafe { *exp = exponent };
    }
    value
}

unsafe fn modf_impl(x: f64, iptr: *mut f64) -> f64 {
    let (frac, integer) = raven_libc_m::modf(x);
    if !iptr.is_null() {
        // SAFETY: the C contract says `iptr` is writable when non-NULL.
        unsafe { *iptr = integer };
    }
    frac
}

unsafe fn modff_impl(x: f32, iptr: *mut f32) -> f32 {
    let (frac, integer) = raven_libc_m::modff(x);
    if !iptr.is_null() {
        // SAFETY: the C contract says `iptr` is writable when non-NULL.
        unsafe { *iptr = integer };
    }
    frac
}

/// `frexp`.
///
/// # Safety
/// `exp` is NULL or points to a writable `int`.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub unsafe extern "sysv64" fn frexp(x: f64, exp: *mut i32) -> f64 {
    unsafe { frexp_impl(x, exp) }
}

/// `frexp`.
///
/// # Safety
/// `exp` is NULL or points to a writable `int`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn frexp(x: f64, exp: *mut i32) -> f64 {
    unsafe { frexp_impl(x, exp) }
}

/// `frexpf`.
///
/// # Safety
/// `exp` is NULL or points to a writable `int`.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub unsafe extern "sysv64" fn frexpf(x: f32, exp: *mut i32) -> f32 {
    unsafe { frexpf_impl(x, exp) }
}

/// `frexpf`.
///
/// # Safety
/// `exp` is NULL or points to a writable `int`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn frexpf(x: f32, exp: *mut i32) -> f32 {
    unsafe { frexpf_impl(x, exp) }
}

/// `modf`.
///
/// # Safety
/// `iptr` is NULL or points to a writable `double`.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub unsafe extern "sysv64" fn modf(x: f64, iptr: *mut f64) -> f64 {
    unsafe { modf_impl(x, iptr) }
}

/// `modf`.
///
/// # Safety
/// `iptr` is NULL or points to a writable `double`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn modf(x: f64, iptr: *mut f64) -> f64 {
    unsafe { modf_impl(x, iptr) }
}

/// `modff`.
///
/// # Safety
/// `iptr` is NULL or points to a writable `float`.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub unsafe extern "sysv64" fn modff(x: f32, iptr: *mut f32) -> f32 {
    unsafe { modff_impl(x, iptr) }
}

/// `modff`.
///
/// # Safety
/// `iptr` is NULL or points to a writable `float`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn modff(x: f32, iptr: *mut f32) -> f32 {
    unsafe { modff_impl(x, iptr) }
}
