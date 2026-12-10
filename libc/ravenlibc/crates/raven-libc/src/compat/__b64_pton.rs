// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `__b64_pton`: the FreeBSD `resolv.h` mapping of `b64_pton` to the internal
//! name. The decoder is the existing BSD `base64.c` port.

use core::ffi::{c_char, c_int};

/// `__b64_pton`.
///
/// # Safety
/// `src` is NUL terminated and `target` is writable for `targsize` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __b64_pton(src: *const c_char, target: *mut u8, targsize: usize) -> c_int {
    // SAFETY: forwarded caller contract.
    unsafe { crate::compat::b64_pton::b64_pton(src, target, targsize) }
}

#[cfg(test)]
#[path = "__b64_pton_ut.rs"]
mod tests;
