// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `getlogin_r(3)`.
use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::ERANGE;

/// Copy the session name into the caller's buffer (`ERANGE` when it does not fit).
///
/// NetBSD `lib/libc/gen/getlogin.c` `getlogin_r`: the length is
/// `strlen(name) + 1`, the buffer receives the name and a NUL, and a short
/// buffer returns `ERANGE`. An empty name is a 1-byte copy, not an error.
pub(crate) fn copy_name(name: &[u8], buffer: *mut c_char, size: usize) -> c_int {
    if buffer.is_null() || name.len().saturating_add(1) > size {
        return ERANGE;
    }
    // SAFETY: the caller's writable buffer of `size` bytes.
    let out = unsafe { crate::ffi::cast::bytes_mut(buffer.cast(), size) };
    let Some(copy) = out.get_mut(..name.len()) else {
        return ERANGE;
    };
    copy.copy_from_slice(name);
    if let Some(last) = out.get_mut(name.len()) {
        *last = 0;
    }
    0
}

/// `getlogin_r`.
///
/// # Safety
/// `buffer` points to `size` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getlogin_r(buffer: *mut c_char, size: usize) -> c_int {
    let name = match crate::ffi::map_proc::login(&crate::ffi::procbackend::backend()) {
        Ok(name) => name,
        Err(error) => return i32::from(crate::ffi::map_proc::error(error).0),
    };
    copy_name(&name, buffer, size)
}

#[cfg(test)]
#[path = "getlogin_r_ut.rs"]
mod tests;
