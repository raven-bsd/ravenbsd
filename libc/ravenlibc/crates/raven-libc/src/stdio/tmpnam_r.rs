// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `tmpnam_r`: the reentrant `tmpnam` form in its own member so the archive
//! keeps four C text symbols per object.

use core::ffi::c_char;

/// `tmpnam_r`: returns NULL when the caller buffer is NULL, otherwise writes
/// the name into the caller's buffer through `tmpnam`.
///
/// # Safety
/// `buffer` is NULL or writable for `L_tmpnam` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tmpnam_r(buffer: *mut c_char) -> *mut c_char {
    if buffer.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: forwarded `tmpnam` contract.
    unsafe { super::tmpfile::tmpnam(buffer) }
}

#[cfg(test)]
#[path = "tmpnam_r_ut.rs"]
mod tests;
