// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `strtold_l`: the C-locale `strtold`; the locale handle is accepted and ignored.
//!
//! The C ABI returns `long double` at the same place as `strtold`; the naked body matches
//! `strtold` because the third argument (the locale) occupies the register that the inner
//! writer replaces with the end pointer.

use core::ffi::c_char;

/// Parse a long double in the C locale (x86-64 x87 result).
///
/// # Safety
/// The compiler-generated C ABI contract applies.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtold_l() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 24",
        "mov rdx, rsi",
        "mov rsi, rdi",
        "lea rdi, [rsp]",
        "call {inner}",
        "fld tbyte ptr [rsp]",
        "add rsp, 24",
        "ret",
        inner = sym crate::stdlib::strtold::strtold_inner,
    )
}

/// Parse a long double in the C locale (aarch64 binary128 in `v0`).
///
/// # Safety
/// The compiler-generated C ABI contract applies.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtold_l() -> ! {
    core::arch::naked_asm!(
        ".arch armv8-a",
        "sub sp, sp, #32",
        "str x30, [sp, #16]",
        "mov x2, x1",
        "mov x1, x0",
        "mov x0, sp",
        "bl {inner}",
        "ldr q0, [sp]",
        "ldr x30, [sp, #16]",
        "add sp, sp, #32",
        "ret",
        inner = sym crate::stdlib::strtold::strtold_inner,
    )
}
