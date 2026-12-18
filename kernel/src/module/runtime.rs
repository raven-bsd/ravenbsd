// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The C ABI for the string routines used by freestanding signed modules.

use core::ffi::{c_int, c_void};

use raven_libc_str::raw;

pub(super) fn resolve_string_symbol(symbol: &str) -> Option<*const ()> {
    let address = match symbol {
        "memchr" => memchr as *const (),
        "strcmp" => strcmp as *const (),
        "strcpy" => strcpy as *const (),
        "strlcat" => strlcat as *const (),
        "strlen" => strlen as *const (),
        "strncmp" => strncmp as *const (),
        "strncpy" => strncpy as *const (),
        _ => return None,
    };
    Some(address)
}

unsafe extern "C" fn memchr(source: *const c_void, byte: c_int, length: usize) -> *mut c_void {
    // SAFETY: the C caller supplies a readable range of `length` bytes.
    unsafe { raw::memchr(source.cast(), byte, length).cast() }
}

unsafe extern "C" fn strcmp(left: *const u8, right: *const u8) -> c_int {
    // SAFETY: the C caller supplies two readable NUL-terminated strings.
    unsafe { raw::strcmp(left, right) }
}

unsafe extern "C" fn strcpy(destination: *mut u8, source: *const u8) -> *mut u8 {
    // SAFETY: the caller supplies a C string and enough nonoverlapping writable space for it.
    unsafe { raw::strcpy(destination, source) }
}

unsafe extern "C" fn strlcat(destination: *mut u8, source: *const u8, capacity: usize) -> usize {
    // SAFETY: the caller supplies a C string and a nonoverlapping writable destination.
    unsafe { raw::strlcat(destination, source, capacity) }
}

unsafe extern "C" fn strlen(source: *const u8) -> usize {
    // SAFETY: the caller supplies a readable NUL-terminated string.
    unsafe { raw::strlen(source) }
}

unsafe extern "C" fn strncmp(left: *const u8, right: *const u8, limit: usize) -> c_int {
    // SAFETY: both ranges are readable up to `limit` bytes or their first NUL.
    unsafe { raw::strncmp(left, right, limit) }
}

unsafe extern "C" fn strncpy(destination: *mut u8, source: *const u8, length: usize) -> *mut u8 {
    // SAFETY: source is readable up to `length` or its first NUL; destination is nonoverlapping.
    unsafe { raw::strncpy(destination, source, length) }
}
