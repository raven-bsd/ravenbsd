// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `argz_delete`, `argz_insert`, `argz_replace` and `argz_next`.
#![allow(clippy::arithmetic_side_effects)] // the vector offsets are bounded by the caller's length.

use super::*;
use core::ffi::c_char;
use raven_libc_abi::errno::{EINVAL, ENOMEM};

/// `argz_delete`: remove `entry` from the vector.
///
/// # Safety
/// `argz`/`argz_len` are readable/writable; `entry` is NULL or inside the vector.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_delete(
    argz: *mut *mut c_char,
    argz_len: *mut usize,
    entry: *mut c_char,
) -> c_int {
    if argz.is_null() || argz_len.is_null() || entry.is_null() {
        return 0;
    }
    // SAFETY: the caller's C string.
    let entry_len = unsafe { string(entry) }.len().saturating_add(1);
    // SAFETY: the caller's readable length and pointer.
    let base = unsafe { *argz } as usize;
    // SAFETY: the caller's readable length.
    let total = unsafe { *argz_len };
    let start = entry as usize;
    let end = base.saturating_add(total);
    let source = start.saturating_add(entry_len);
    if start < base || source > end {
        return error(EINVAL);
    }
    // SAFETY: `source..end` and `start..` are inside the same block.
    unsafe {
        ptr::copy(source as *const u8, start as *mut u8, end - source);
        *argz_len = total - entry_len;
    }
    // SAFETY: the caller's readable length and pointer.
    let remaining = unsafe { *argz_len };
    if remaining == 0 {
        // SAFETY: the caller's live vector.
        free(unsafe { *argz }.cast::<u8>());
        // SAFETY: the caller's writable pointer.
        unsafe { *argz = ptr::null_mut() };
        return 0;
    }
    // SAFETY: the caller's live vector.
    let shrunk = realloc(unsafe { *argz }.cast::<u8>(), remaining);
    if shrunk.is_null() {
        return error(ENOMEM);
    }
    // SAFETY: the caller's writable pointer.
    unsafe { *argz = shrunk.cast::<c_char>() };
    0
}

/// `argz_insert`: insert `entry` before `before`, or append when `before` is NULL.
///
/// # Safety
/// `argz`/`argz_len` are readable/writable; `before` is NULL or inside the vector; `entry`
/// is a C string.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_insert(
    argz: *mut *mut c_char,
    argz_len: *mut usize,
    before: *mut c_char,
    entry: *const c_char,
) -> c_int {
    if before.is_null() {
        // SAFETY: the caller's vector and C string.
        return unsafe { super::argz2::argz_add(argz, argz_len, entry) };
    }
    if argz.is_null() || argz_len.is_null() || entry.is_null() {
        return error(EINVAL);
    }
    // SAFETY: the caller's readable pointer and length.
    let base = unsafe { *argz };
    // SAFETY: the caller's readable length.
    let total = unsafe { *argz_len };
    let start = base as usize;
    let end = start.saturating_add(total);
    let position = before as usize;
    if position < start || position >= end {
        return error(EINVAL);
    }
    let mut target = before;
    // SAFETY: walk back to the start of the entry that contains `before`.
    while target as usize != start && unsafe { *target.sub(1) } != 0 {
        // SAFETY: `target` is inside the vector.
        target = unsafe { target.sub(1) };
    }
    let delta = (target as usize) - start;
    // SAFETY: the caller's C string.
    let entry_len = unsafe { string(entry) }.len().saturating_add(1);
    let grown_len = match total.checked_add(entry_len) {
        Some(value) => value,
        None => return error(ENOMEM),
    };
    // SAFETY: the caller's live vector.
    let grown = realloc(base.cast::<u8>(), grown_len);
    if grown.is_null() {
        return error(ENOMEM);
    }
    // SAFETY: the block has `grown_len` bytes; the trailing part moves by `entry_len`.
    unsafe {
        ptr::copy(
            grown.add(delta),
            grown.add(delta + entry_len),
            total - delta,
        );
        ptr::copy_nonoverlapping(entry.cast::<u8>(), grown.add(delta), entry_len);
        *argz = grown.cast::<c_char>();
        *argz_len = grown_len;
    }
    0
}

/// `argz_replace`: replace every non-overlapping occurrence of `str` with `with`.
///
/// # Safety
/// `argz`/`argz_len` are readable/writable; `str`/`with` are C strings; `replace_count` is
/// NULL or writable.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_replace(
    argz: *mut *mut c_char,
    argz_len: *mut usize,
    str_in: *const c_char,
    with: *const c_char,
    replace_count: *mut u32,
) -> c_int {
    if argz.is_null() || argz_len.is_null() || str_in.is_null() || with.is_null() {
        return error(EINVAL);
    }
    // SAFETY: the caller's C strings and length.
    let needle = unsafe { string(str_in) };
    // SAFETY: the caller's C string.
    let replacement = unsafe { string(with) };
    if needle.is_empty() {
        return error(EINVAL);
    }
    // SAFETY: the caller's readable length and pointer.
    let total = unsafe { *argz_len };
    // SAFETY: the caller's readable pointer.
    let pointer = unsafe { *argz };
    let old = if total == 0 {
        &[][..]
    } else if pointer.is_null() {
        return error(EINVAL);
    } else {
        // SAFETY: the caller's readable vector.
        unsafe { core::slice::from_raw_parts(pointer.cast::<u8>(), total) }
    };
    let mut count = 0usize;
    let mut cursor = 0usize;
    while let Some((_, end)) = find_from(old, needle, cursor) {
        count = count.saturating_add(1);
        cursor = end;
    }
    if !replace_count.is_null() {
        // SAFETY: the caller's writable count.
        unsafe { *replace_count = u32::try_from(count).unwrap_or(u32::MAX) };
    }
    if count == 0 {
        return 0;
    }
    let difference = replacement.len() as isize - needle.len() as isize;
    let new_total = total as isize + difference.saturating_mul(count as isize);
    if new_total < 0 {
        return error(ENOMEM);
    }
    let new_total = new_total as usize;
    let fresh = alloc(new_total);
    if fresh.is_null() {
        return error(ENOMEM);
    }
    let mut written = 0usize;
    let mut last = 0usize;
    let mut cursor = 0usize;
    while let Some((start, end)) = find_from(old, needle, cursor) {
        let copy = start - last;
        // SAFETY: `written + copy + replacement.len() <= new_total`.
        unsafe {
            ptr::copy_nonoverlapping(old.as_ptr().add(last), fresh.add(written), copy);
            written += copy;
            ptr::copy_nonoverlapping(replacement.as_ptr(), fresh.add(written), replacement.len());
            written += replacement.len();
        }
        last = end;
        cursor = end;
    }
    let tail = old.len() - last;
    // SAFETY: the tail fits `new_total`.
    unsafe { ptr::copy_nonoverlapping(old.as_ptr().add(last), fresh.add(written), tail) };
    written += tail;
    if written != new_total {
        free(fresh);
        return error(EINVAL);
    }
    if new_total == 0 {
        // SAFETY: the caller's live vector.
        free(unsafe { *argz }.cast::<u8>());
        // SAFETY: the caller's writable pointer and length.
        unsafe {
            *argz = ptr::null_mut();
            *argz_len = 0;
        }
        free(fresh);
        return 0;
    }
    // SAFETY: the caller's live vector.
    let grown = realloc(unsafe { *argz }.cast::<u8>(), new_total);
    if grown.is_null() {
        free(fresh);
        return error(ENOMEM);
    }
    // SAFETY: `grown` has `new_total` bytes; `fresh` has the same.
    unsafe {
        ptr::copy_nonoverlapping(fresh, grown, new_total);
        *argz = grown.cast::<c_char>();
        *argz_len = new_total;
    }
    free(fresh);
    0
}

/// `argz_next`: the next entry after `entry`, or the first when `entry` is NULL.
///
/// # Safety
/// `argz` points to `argz_len` readable bytes; `entry` is NULL or inside the vector.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn argz_next(
    argz: *const c_char,
    argz_len: usize,
    entry: *const c_char,
) -> *mut c_char {
    if entry.is_null() {
        return if argz_len > 0 {
            argz.cast_mut()
        } else {
            ptr::null_mut()
        };
    }
    let mut position = entry;
    // SAFETY: `entry` is inside the vector and NUL-terminated.
    while unsafe { *position } != 0 {
        // SAFETY: `position` advances inside the vector.
        position = unsafe { position.add(1) };
    }
    // SAFETY: the entry is NUL-terminated and inside the vector.
    position = unsafe { position.add(1) };
    let end = (argz as usize).saturating_add(argz_len);
    if position as usize >= end {
        ptr::null_mut()
    } else {
        position.cast_mut()
    }
}
