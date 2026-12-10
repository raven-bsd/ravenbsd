// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `frexp`, `frexpf`, `modf` and `modff`.
//!
//! The x86-64 libc sysroot is compiled for the soft-float `x86_64-unknown-none` target, so
//! its C entry points read `double` arguments from general registers. A C caller uses the
//! SysV hard-float ABI (argument in `xmm0`, second argument in `rdi`); each export below is a
//! naked shim that moves those registers and the `rax` result back to `xmm0`.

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
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn frexp() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "mov rsi, rdi",
        "movq rdi, xmm0",
        "call {f}",
        "movq xmm0, rax",
        "add rsp, 8",
        "ret",
        f = sym frexp_impl,
    )
}

/// `frexp`.
///
/// # Safety
/// `exp` is NULL or points to a writable `int`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn frexp(x: f64, exp: *mut i32) -> f64 {
    // SAFETY: the caller's C contract: `exp` is NULL or writable; the impl checks NULL.
    unsafe { frexp_impl(x, exp) }
}

/// `frexpf`.
///
/// # Safety
/// `exp` is NULL or points to a writable `int`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn frexpf() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "mov esi, edi",
        "movd edi, xmm0",
        "call {f}",
        "movd xmm0, eax",
        "add rsp, 8",
        "ret",
        f = sym frexpf_impl,
    )
}

/// `frexpf`.
///
/// # Safety
/// `exp` is NULL or points to a writable `int`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn frexpf(x: f32, exp: *mut i32) -> f32 {
    // SAFETY: the caller's C contract: `exp` is NULL or writable; the impl checks NULL.
    unsafe { frexpf_impl(x, exp) }
}

/// `modf`.
///
/// # Safety
/// `iptr` is NULL or points to a writable `double`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn modf() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "mov rsi, rdi",
        "movq rdi, xmm0",
        "call {f}",
        "movq xmm0, rax",
        "add rsp, 8",
        "ret",
        f = sym modf_impl,
    )
}

/// `modf`.
///
/// # Safety
/// `iptr` is NULL or points to a writable `double`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn modf(x: f64, iptr: *mut f64) -> f64 {
    // SAFETY: the caller's C contract: `iptr` is NULL or writable; the impl checks NULL.
    unsafe { modf_impl(x, iptr) }
}

/// `modff`.
///
/// # Safety
/// `iptr` is NULL or points to a writable `float`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn modff() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "mov rsi, rdi",
        "movd edi, xmm0",
        "call {f}",
        "movd xmm0, eax",
        "add rsp, 8",
        "ret",
        f = sym modff_impl,
    )
}

/// `modff`.
///
/// # Safety
/// `iptr` is NULL or points to a writable `float`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn modff(x: f32, iptr: *mut f32) -> f32 {
    // SAFETY: the caller's C contract: `iptr` is NULL or writable; the impl checks NULL.
    unsafe { modff_impl(x, iptr) }
}
