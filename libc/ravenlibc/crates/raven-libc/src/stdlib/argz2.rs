// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `argz_stringify`, `argz_append`, `argz_add` and `argz_add_sep`.
#![allow(clippy::arithmetic_side_effects)] // the vector offsets are bounded by the caller's length.

use super::*;
use core::ffi::c_char;
use raven_libc_abi::errno::{EINVAL, ENOMEM};

/// `argz_stringify`: replace the internal NULs with `sep`, keeping the last one.
///
/// # Safety
/// `argz` points to `argz_len` writable bytes.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_stringify(argz: *mut c_char, argz_len: usize, sep: c_int) {
    if argz.is_null() || argz_len <= 1 {
        return;
    }
    // SAFETY: the caller's writable vector; the final NUL is not touched.
    let bytes = unsafe { core::slice::from_raw_parts_mut(argz.cast::<u8>(), argz_len - 1) };
    for byte in bytes.iter_mut() {
        if *byte == 0 {
            *byte = sep as u8;
        }
    }
}

/// `argz_append`: append `buf_len` bytes to the vector.
///
/// # Safety
/// `argz`/`argz_len` are readable/writable; `buf` is `buf_len` readable bytes.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_append(
    argz: *mut *mut c_char,
    argz_len: *mut usize,
    buf: *const c_char,
    buf_len: usize,
) -> c_int {
    if argz.is_null() || argz_len.is_null() || (buf.is_null() && buf_len != 0) {
        return error(EINVAL);
    }
    if buf_len == 0 {
        return 0;
    }
    // SAFETY: the caller's readable length.
    let last = unsafe { *argz_len };
    let total = match last.checked_add(buf_len) {
        Some(value) => value,
        None => return error(ENOMEM),
    };
    // SAFETY: the caller's live vector.
    let grown = realloc(unsafe { *argz }.cast::<u8>(), total);
    if grown.is_null() {
        return error(ENOMEM);
    }
    // SAFETY: `total` bytes; `buf` has `buf_len` readable bytes.
    unsafe {
        ptr::copy_nonoverlapping(buf.cast::<u8>(), grown.add(last), buf_len);
        *argz = grown.cast::<c_char>();
        *argz_len = total;
    }
    0
}

/// `argz_add`: append one NUL-terminated string (including its NUL).
///
/// # Safety
/// `argz`/`argz_len` are readable/writable; `str` is NULL or a C string.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_add(
    argz: *mut *mut c_char,
    argz_len: *mut usize,
    str_in: *const c_char,
) -> c_int {
    if str_in.is_null() {
        return 0;
    }
    // SAFETY: the caller's C string.
    let bytes = unsafe { string(str_in) };
    // SAFETY: the caller's vector contract.
    unsafe { argz_append(argz, argz_len, str_in, bytes.len().saturating_add(1)) }
}

/// `argz_add_sep`: split `string` on `sep` and append every part.
///
/// # Safety
/// `argz`/`argz_len` are readable/writable; `string` is NULL or a C string.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_add_sep(
    argz: *mut *mut c_char,
    argz_len: *mut usize,
    string_in: *const c_char,
    sep: c_int,
) -> c_int {
    if string_in.is_null() {
        return 0;
    }
    let mut part: *mut c_char = ptr::null_mut();
    let mut part_len = 0usize;
    // SAFETY: the caller's C string and the local outputs.
    let created =
        unsafe { super::argz1::argz_create_sep(string_in, sep, &mut part, &mut part_len) };
    if created != 0 {
        return created;
    }
    if part_len == 0 {
        return 0;
    }
    // SAFETY: `part` is a live vector of `part_len` bytes.
    let appended = unsafe { argz_append(argz, argz_len, part, part_len) };
    free(part.cast::<u8>());
    appended
}
