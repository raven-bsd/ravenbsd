// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `wmempcpy`, kept outside the `wcs` member family so each archive member carries at most
//! four global text symbols (the `mkmap` K4 contract).

/// `wmempcpy`.
///
/// # Safety
/// `dst` and `src` are arrays readable/writable for `n` units and do not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wmempcpy(dst: *mut u32, src: *const u32, n: usize) -> *mut u32 {
    // SAFETY: forwarded C contract.
    unsafe { crate::wchar::wcs::wmempcpy_impl(dst, src, n) }
}
