// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `fma`, `fmaf`, `ilogb` and `ilogbf`.

/// `fma` body; the x86-64 export marshals the SysV hard-float arguments.
fn fma_entry(x: f64, y: f64, z: f64) -> f64 {
    raven_libc_m::fma(x, y, z)
}

/// `fmaf` body.
fn fmaf_entry(x: f32, y: f32, z: f32) -> f32 {
    raven_libc_m::fmaf(x, y, z)
}

/// `ilogb` body.
fn ilogb_entry(x: f64) -> i32 {
    raven_libc_m::ilogb(x)
}

/// `ilogbf` body.
fn ilogbf_entry(x: f32) -> i32 {
    raven_libc_m::ilogbf(x)
}

/// `fma`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fma() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "movq rdi, xmm0",
        "movq rsi, xmm1",
        "movq rdx, xmm2",
        "call {f}",
        "movq xmm0, rax",
        "add rsp, 8",
        "ret",
        f = sym fma_entry,
    )
}

/// `fma`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn fma(x: f64, y: f64, z: f64) -> f64 {
    fma_entry(x, y, z)
}

/// `fmaf`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fmaf() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "movd edi, xmm0",
        "movd esi, xmm1",
        "movd edx, xmm2",
        "call {f}",
        "movd xmm0, eax",
        "add rsp, 8",
        "ret",
        f = sym fmaf_entry,
    )
}

/// `fmaf`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn fmaf(x: f32, y: f32, z: f32) -> f32 {
    fmaf_entry(x, y, z)
}

/// `ilogb`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ilogb() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "movq rdi, xmm0",
        "call {f}",
        "add rsp, 8",
        "ret",
        f = sym ilogb_entry,
    )
}

/// `ilogb`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn ilogb(x: f64) -> i32 {
    ilogb_entry(x)
}

/// `ilogbf`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ilogbf() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "movd edi, xmm0",
        "call {f}",
        "add rsp, 8",
        "ret",
        f = sym ilogbf_entry,
    )
}

/// `ilogbf`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn ilogbf(x: f32) -> i32 {
    ilogbf_entry(x)
}
