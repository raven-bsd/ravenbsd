// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `strtoq(3)`: the BSD `quad_t` spelling of `strtoll`.
//!
//! Transpiled from FreeBSD `lib/libc/stdlib/strtol.c` (BSD-3-Clause), where
//! `strtoq` and `strtoll` are the same conversion; Raven's `strtoll` already
//! returns the 64-bit `long` on every LP64 target, so this forwards.

use core::ffi::{c_char, c_int, c_long};

/// `strtoq`.
///
/// # Safety
/// As `strtoll`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtoq(s: *const c_char, endptr: *mut *mut c_char, base: c_int) -> c_long {
    // SAFETY: the caller's `strtoll` contract.
    unsafe { crate::stdlib::strtol::strtoll(s, endptr, base) }
}

#[cfg(test)]
#[path = "strtoq_ut.rs"]
mod tests;
