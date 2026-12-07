// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `_getshort`: the BIND network-order 16-bit read.
//!
//! Transpiled from FreeBSD `lib/libc/resolv/res_comp.c`
//! (`freebsd=133344405f532bd54ff3629a77d4c4e062f01fdb`), where
//! `_getshort(src)` is `ns_get16(src)`: two big-endian bytes.

use core::ffi::c_ushort;

/// `_getshort`.
///
/// # Safety
/// `src` is readable for two bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _getshort(src: *const u8) -> c_ushort {
    // SAFETY: the caller grants two readable bytes.
    let bytes = unsafe { [*src, *src.add(1)] };
    c_ushort::from(u16::from_be_bytes(bytes))
}

#[cfg(test)]
#[path = "_getshort_ut.rs"]
mod tests;
