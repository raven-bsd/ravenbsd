// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `argz_create`, `argz_create_sep`, `argz_count` and `argz_extract`.
#![allow(clippy::arithmetic_side_effects)] // the vector offsets are bounded by the caller's length.

use super::*;
use core::ffi::c_char;
use raven_libc_abi::errno::{EINVAL, ENOMEM};

/// `argz_create`: pack a NULL-terminated argv into one NUL-separated block.
///
/// # Safety
/// `argv` is a NULL-terminated array of C strings; `argz`/`argz_len` are writable.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_create(
    argv: *const *const c_char,
    argz: *mut *mut c_char,
    argz_len: *mut usize,
) -> c_int {
    if argz.is_null() || argz_len.is_null() {
        return error(EINVAL);
    }
    // SAFETY: the caller's writable length.
    unsafe { *argz_len = 0 };
    if argv.is_null() {
        // SAFETY: the caller's writable pointer.
        unsafe { *argz = ptr::null_mut() };
        return 0;
    }
    let mut index = 0usize;
    let mut total = 0usize;
    loop {
        // SAFETY: the caller's NULL-terminated argv.
        let item = unsafe { *argv.add(index) };
        if item.is_null() {
            break;
        }
        // SAFETY: `item` is a C string.
        let length = unsafe { string(item) }.len().saturating_add(1);
        total = match total.checked_add(length) {
            Some(value) => value,
            None => return error(ENOMEM),
        };
        index = index.saturating_add(1);
    }
    if total == 0 {
        // SAFETY: the caller's writable pointer.
        unsafe { *argz = ptr::null_mut() };
        return 0;
    }
    let buffer = alloc(total);
    if buffer.is_null() {
        return error(ENOMEM);
    }
    let mut offset = 0usize;
    for position in 0..index {
        // SAFETY: the caller's NULL-terminated argv.
        let item = unsafe { *argv.add(position) };
        // SAFETY: `item` is a C string.
        let bytes = unsafe { string(item) };
        // SAFETY: the block has `total` bytes; `offset + bytes.len() + 1` fits.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.add(offset), bytes.len());
            *buffer.add(offset + bytes.len()) = 0;
        }
        offset = offset.saturating_add(bytes.len()).saturating_add(1);
    }
    // SAFETY: the caller's writable outputs.
    unsafe {
        *argz = buffer.cast::<c_char>();
        *argz_len = total;
    }
    0
}

/// `argz_create_sep`: split `string` on `sep` into the NUL-separated block.
///
/// # Safety
/// `string` is a C string; `argz`/`argz_len` are writable.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_create_sep(
    string_in: *const c_char,
    sep: c_int,
    argz: *mut *mut c_char,
    argz_len: *mut usize,
) -> c_int {
    if argz.is_null() || argz_len.is_null() {
        return error(EINVAL);
    }
    // SAFETY: the caller's writable outputs.
    unsafe {
        *argz_len = 0;
        *argz = ptr::null_mut();
    }
    if string_in.is_null() {
        return 0;
    }
    // SAFETY: the caller's C string.
    let bytes = unsafe { string(string_in) };
    if bytes.is_empty() {
        return 0;
    }
    let delimiter = sep as u8;
    let mut total = 0usize;
    for token in bytes.split(|byte| *byte == delimiter) {
        total = match total.checked_add(token.len().saturating_add(1)) {
            Some(value) => value,
            None => return error(ENOMEM),
        };
    }
    let buffer = alloc(total);
    if buffer.is_null() {
        return error(ENOMEM);
    }
    let mut offset = 0usize;
    for token in bytes.split(|byte| *byte == delimiter) {
        // SAFETY: the block has `total` bytes; the tokens sum to it.
        unsafe {
            ptr::copy_nonoverlapping(token.as_ptr(), buffer.add(offset), token.len());
            *buffer.add(offset + token.len()) = 0;
        }
        offset = offset.saturating_add(token.len()).saturating_add(1);
    }
    // SAFETY: the caller's writable outputs.
    unsafe {
        *argz = buffer.cast::<c_char>();
        *argz_len = total;
    }
    0
}

/// `argz_count`: the number of NUL-separated entries.
///
/// # Safety
/// `argz` points to `argz_len` readable bytes or is NULL with `argz_len` zero.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_count(argz: *const c_char, argz_len: usize) -> usize {
    if argz.is_null() || argz_len == 0 {
        return 0;
    }
    // SAFETY: the caller's readable vector.
    let bytes = unsafe { core::slice::from_raw_parts(argz.cast::<u8>(), argz_len) };
    bytes.iter().filter(|byte| **byte == 0).count()
}

/// `argz_extract`: fill `argv` with pointers into `argz` and a NULL terminator.
///
/// # Safety
/// `argz` points to `argz_len` readable bytes; `argv` has `argz_count(...) + 1` slots.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_extract(argz: *mut c_char, argz_len: usize, argv: *mut *mut c_char) {
    if argv.is_null() {
        return;
    }
    // SAFETY: the caller's readable vector.
    let count = unsafe { argz_count(argz, argz_len) };
    if argz.is_null() {
        // SAFETY: the caller's writable argv has at least one slot.
        unsafe { *argv = ptr::null_mut() };
        return;
    }
    if argz_len > 1 {
        let mut position = argz_len - 2;
        let mut filled = 0usize;
        loop {
            // SAFETY: `position < argz_len`.
            if unsafe { *argz.add(position) } == 0 {
                filled = filled.saturating_add(1);
                // SAFETY: `count - filled` is a valid argv slot.
                unsafe { *argv.add(count - filled) = argz.add(position + 1) };
            }
            if position == 0 {
                break;
            }
            position -= 1;
        }
    }
    // SAFETY: the caller's writable argv.
    unsafe {
        *argv = argz;
        *argv.add(count) = ptr::null_mut();
    }
}
