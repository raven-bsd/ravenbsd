// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `_mktemp(3)`: the historical name of `mktemp(3)`.
// RavenBSD: transpiled from freebsd:lib/libc/stdio/mktemp.c @ 133344405f532bd54ff3629a77d4c4e062f01fdb
//!
//! Transpiled from FreeBSD `lib/libc/stdio/mktemp.c`
//! (`freebsd=133344405f532bd54ff3629a77d4c4e062f01fdb`): `_mktemp` is the
//! deprecated entry point and `mktemp` returns it; the contract is identical,
//! including no file creation and the `ENOENT`-style tail switch.

use core::ffi::c_char;

/// `_mktemp`: alias of `mktemp`.
///
/// # Safety
/// `path` is a writable NUL-terminated string with six trailing `X` characters.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _mktemp(path: *mut c_char) -> *mut c_char {
    // SAFETY: the caller's `mktemp` contract.
    unsafe { crate::stdlib::mktemp::mktemp(path) }
}

#[cfg(test)]
#[path = "mktemp_legacy_ut.rs"]
mod tests;
