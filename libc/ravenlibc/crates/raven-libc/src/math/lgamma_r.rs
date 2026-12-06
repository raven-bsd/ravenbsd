// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `lgamma_r`, `lgammaf_r`, `jn` and `jnf`.

/// `lgamma_r` body.
///
/// # Safety
/// `sign` is NULL or points to a writable `int`.
unsafe fn lgamma_r_entry(x: f64, sign: *mut i32) -> f64 {
    let (value, sign_value) = raven_libc_m::lgamma_r(x);
    if !sign.is_null() {
        // SAFETY: the C contract says `sign` is writable when non-NULL.
        unsafe { *sign = sign_value };
    }
    value
}

/// `lgammaf_r` body.
///
/// # Safety
/// `sign` is NULL or points to a writable `int`.
unsafe fn lgammaf_r_entry(x: f32, sign: *mut i32) -> f32 {
    let (value, sign_value) = raven_libc_m::lgammaf_r(x);
    if !sign.is_null() {
        // SAFETY: the C contract says `sign` is writable when non-NULL.
        unsafe { *sign = sign_value };
    }
    value
}

/// `jn` body.
fn jn_entry(n: i32, x: f64) -> f64 {
    raven_libc_m::jn(n, x)
}

/// `jnf` body.
fn jnf_entry(n: i32, x: f32) -> f32 {
    raven_libc_m::jnf(n, x)
}

/// `lgamma_r`.
///
/// # Safety
/// `sign` is NULL or points to a writable `int`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lgamma_r() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "mov rsi, rdi",
        "movq rdi, xmm0",
        "call {f}",
        "movq xmm0, rax",
        "add rsp, 8",
        "ret",
        f = sym lgamma_r_entry,
    )
}

/// `lgamma_r`.
///
/// # Safety
/// `sign` is NULL or points to a writable `int`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lgamma_r(x: f64, sign: *mut i32) -> f64 {
    // SAFETY: the caller's C contract: `sign` is NULL or writable; the entry checks NULL.
    unsafe { lgamma_r_entry(x, sign) }
}

/// `lgammaf_r`.
///
/// # Safety
/// `sign` is NULL or points to a writable `int`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lgammaf_r() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "mov esi, edi",
        "movd edi, xmm0",
        "call {f}",
        "movd xmm0, eax",
        "add rsp, 8",
        "ret",
        f = sym lgammaf_r_entry,
    )
}

/// `lgammaf_r`.
///
/// # Safety
/// `sign` is NULL or points to a writable `int`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lgammaf_r(x: f32, sign: *mut i32) -> f32 {
    // SAFETY: the caller's C contract: `sign` is NULL or writable; the entry checks NULL.
    unsafe { lgammaf_r_entry(x, sign) }
}

/// `jn`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jn() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "movq rsi, xmm0",
        "call {f}",
        "movq xmm0, rax",
        "add rsp, 8",
        "ret",
        f = sym jn_entry,
    )
}

/// `jn`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn jn(n: i32, x: f64) -> f64 {
    jn_entry(n, x)
}

/// `jnf`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jnf() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "movd esi, xmm0",
        "call {f}",
        "movd xmm0, eax",
        "add rsp, 8",
        "ret",
        f = sym jnf_entry,
    )
}

/// `jnf`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn jnf(n: i32, x: f32) -> f32 {
    jnf_entry(n, x)
}
