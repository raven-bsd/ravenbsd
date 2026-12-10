// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `__b64_ntop`: the FreeBSD `resolv.h` mapping of `b64_ntop` to the internal
//! name (`include/resolv.h`: `#define b64_ntop __b64_ntop`). The encoder is the
//! existing BSD `base64.c` port; this file only exports the second name.

use core::ffi::{c_char, c_int};

/// `__b64_ntop`.
///
/// # Safety
/// `src` is readable for `srclength` bytes and `target` is writable for
/// `targsize` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __b64_ntop(
    src: *const u8,
    srclength: usize,
    target: *mut c_char,
    targsize: usize,
) -> c_int {
    // SAFETY: forwarded caller contract.
    unsafe { crate::compat::b64_ntop::b64_ntop(src, srclength, target, targsize) }
}

#[cfg(test)]
#[path = "__b64_ntop_ut.rs"]
mod tests;
