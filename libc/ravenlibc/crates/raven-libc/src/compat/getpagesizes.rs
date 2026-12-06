// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `getpagesizes`: the FreeBSD/Solaris page-size array with Raven's single page size.

use core::ffi::c_int;

/// `getpagesizes`: fill the first entry and report one supported size.
///
/// # Safety
/// `pages` is NULL or writable for `nelem` `size_t` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpagesizes(pages: *mut usize, nelem: c_int) -> c_int {
    // SAFETY: `getpagesize` takes no arguments and reads no caller memory.
    let size = unsafe { crate::p1c_exports::getpagesize() };
    if !pages.is_null() && nelem > 0 {
        // SAFETY: the caller supplies `nelem` writable entries and nelem > 0.
        unsafe { *pages = usize::try_from(size).unwrap_or(4096) };
    }
    1
}
