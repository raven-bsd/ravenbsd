// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `strtouq(3)`: the BSD `u_quad_t` spelling of `strtoull`, from FreeBSD
//! `lib/libc/stdlib/strtoul.c` (BSD-3-Clause). It forwards to Raven's
//! 64-bit `strtoull`.

use core::ffi::{c_char, c_int, c_ulong};

/// `strtouq`.
///
/// # Safety
/// As `strtoull`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtouq(
    s: *const c_char,
    endptr: *mut *mut c_char,
    base: c_int,
) -> c_ulong {
    // SAFETY: the caller's `strtoull` contract.
    unsafe { crate::stdlib::strtoul::strtoull(s, endptr, base) }
}

#[cfg(test)]
#[path = "strtouq_ut.rs"]
mod tests;
