// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The GNU `strerror_r` form, in its own codegen unit so `<string.h>` keeps at most four
//! C text symbols per archive member.

use core::ffi::{c_char, c_int};

/// The GNU `strerror_r` form: returns `buf`.
///
/// # Safety
/// `buf` has `n` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __gnu_strerror_r(e: c_int, buf: *mut c_char, n: usize) -> *mut c_char {
    // SAFETY: the caller's contract is the GNU strerror_r contract.
    unsafe { raven_libc_str::raw::gnu_strerror_r(e, buf.cast(), n).cast() }
}
