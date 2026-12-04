// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `isinf`.

/// `isinf` body.
fn isinf_entry(x: f64) -> core::ffi::c_int {
    i32::from(raven_libc_m::isinf(x))
}

/// `isinf`.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn isinf() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "movq rdi, xmm0",
        "call {f}",
        "add rsp, 8",
        "ret",
        f = sym isinf_entry,
    )
}

/// `isinf`.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub extern "C" fn isinf(x: core::ffi::c_double) -> core::ffi::c_int {
    isinf_entry(x)
}
