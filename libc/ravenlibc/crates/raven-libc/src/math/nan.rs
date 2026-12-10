// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `nan` and `nanf`.

use core::ffi::c_char;

/// The tag conversion shared by the two C entry points.
///
/// # Safety
/// `tag` is NULL or a NUL-terminated string.
unsafe fn tag_bytes<'a>(tag: *const c_char) -> &'a [u8] {
    if tag.is_null() {
        &[]
    } else {
        // SAFETY: the caller's string contract.
        unsafe { crate::ffi::cstr::slice(tag) }
    }
}

/// `nan` body; the x86-64 export marshals its result into `xmm0`.
///
/// # Safety
/// As `tag_bytes`.
unsafe fn nan_entry(tag: *const c_char) -> f64 {
    // SAFETY: as `tag_bytes`.
    raven_libc_m::nan(unsafe { tag_bytes(tag) })
}

/// `nanf` body; the x86-64 export marshals its result into `xmm0`.
///
/// # Safety
/// As `tag_bytes`.
unsafe fn nanf_entry(tag: *const c_char) -> f32 {
    // SAFETY: as `tag_bytes`.
    raven_libc_m::nanf(unsafe { tag_bytes(tag) })
}

/// `nan`.
///
/// # Safety
/// `tag` is NULL or a NUL-terminated string.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nan() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "call {f}",
        "movq xmm0, rax",
        "add rsp, 8",
        "ret",
        f = sym nan_entry,
    )
}

/// `nan`.
///
/// # Safety
/// `tag` is NULL or a NUL-terminated string.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nan(tag: *const c_char) -> f64 {
    // SAFETY: the caller's C contract: `tag` is NULL or NUL-terminated; `tag_bytes` checks NULL.
    unsafe { nan_entry(tag) }
}

/// `nanf`.
///
/// # Safety
/// `tag` is NULL or a NUL-terminated string.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nanf() -> ! {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "call {f}",
        "movd xmm0, eax",
        "add rsp, 8",
        "ret",
        f = sym nanf_entry,
    )
}

/// `nanf`.
///
/// # Safety
/// `tag` is NULL or a NUL-terminated string.
#[cfg(not(target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nanf(tag: *const c_char) -> f32 {
    // SAFETY: the caller's C contract: `tag` is NULL or NUL-terminated; `tag_bytes` checks NULL.
    unsafe { nanf_entry(tag) }
}
