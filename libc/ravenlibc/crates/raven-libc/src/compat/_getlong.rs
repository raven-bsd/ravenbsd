// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `_getlong`: the BIND network-order 32-bit read.
//!
//! Transpiled from FreeBSD `lib/libc/resolv/res_comp.c`
//! (`freebsd=133344405f532bd54ff3629a77d4c4e062f01fdb`), where
//! `_getlong(src)` is `ns_get32(src)`: four big-endian bytes.

use core::ffi::c_uint;

/// `_getlong`.
///
/// # Safety
/// `src` is readable for four bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _getlong(src: *const u8) -> c_uint {
    // SAFETY: the caller grants four readable bytes.
    let bytes = unsafe { [*src, *src.add(1), *src.add(2), *src.add(3)] };
    c_uint::from(u32::from_be_bytes(bytes))
}

#[cfg(test)]
#[path = "_getlong_ut.rs"]
mod tests;
