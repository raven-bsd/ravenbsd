// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The GNU `strerror_r` C export, kept outside the `strerror` member family so each archive
//! member carries at most four global text symbols (the `mkmap` K4 contract).

use core::ffi::{c_char, c_int};

/// The GNU `strerror_r` form (the header's `_GNU_SOURCE` name): returns `buf`.
///
/// # Safety
/// `buf` has `n` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __gnu_strerror_r(e: c_int, buf: *mut c_char, n: usize) -> *mut c_char {
    // SAFETY: the caller's contract is the GNU strerror_r contract.
    unsafe { raven_libc_str::raw::gnu_strerror_r(e, buf.cast(), n).cast() }
}
