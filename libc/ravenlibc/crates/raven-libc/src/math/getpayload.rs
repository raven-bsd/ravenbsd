// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `getpayload`, `getpayloadf`, `setpayload` and `setpayloadsig`.

/// `getpayload` body (C `long` result; `long` is 64-bit on every Raven target).
fn getpayload_entry(x: f64) -> i64 {
    i64::try_from(raven_libc_m::getpayload(x)).unwrap_or(i64::MAX)
}

/// `getpayloadf` body.
fn getpayloadf_entry(x: f32) -> i32 {
    i32::try_from(raven_libc_m::getpayloadf(x)).unwrap_or(i32::MAX)
}

/// `setpayload` body.
fn setpayload_entry(x: f64, payload: i64) -> f64 {
    raven_libc_m::setpayload(x, u64::try_from(payload).unwrap_or(0))
}

/// `setpayloadsig` body.
fn setpayloadsig_entry(x: f64, payload: i64) -> f64 {
    raven_libc_m::setpayloadsig(x, u64::try_from(payload).unwrap_or(0))
}

/// `getpayload`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpayload() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "movq rdi, xmm0",
        "call {f}",
        "add rsp, 8",
        "ret",
        f = sym getpayload_entry,
    )
}

/// `getpayload`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn getpayload(x: f64) -> i64 {
    getpayload_entry(x)
}

/// `getpayloadf`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpayloadf() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "movd edi, xmm0",
        "call {f}",
        "add rsp, 8",
        "ret",
        f = sym getpayloadf_entry,
    )
}

/// `getpayloadf`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn getpayloadf(x: f32) -> i32 {
    getpayloadf_entry(x)
}

/// `setpayload`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setpayload() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "mov rsi, rdi",
        "movq rdi, xmm0",
        "call {f}",
        "movq xmm0, rax",
        "add rsp, 8",
        "ret",
        f = sym setpayload_entry,
    )
}

/// `setpayload`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn setpayload(x: f64, payload: i64) -> f64 {
    setpayload_entry(x, payload)
}

/// `setpayloadsig`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setpayloadsig() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "mov rsi, rdi",
        "movq rdi, xmm0",
        "call {f}",
        "movq xmm0, rax",
        "add rsp, 8",
        "ret",
        f = sym setpayloadsig_entry,
    )
}

/// `setpayloadsig`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn setpayloadsig(x: f64, payload: i64) -> f64 {
    setpayloadsig_entry(x, payload)
}
