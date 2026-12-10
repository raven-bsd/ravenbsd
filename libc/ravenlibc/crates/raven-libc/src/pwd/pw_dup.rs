// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `pw_dup(3)`: deep-copy a `struct passwd`.
//!
//! OpenBSD `lib/libc/gen/pw_dup.c` is the donor: one allocation holds the struct followed by
//! the six string fields (`pw_name`, `pw_passwd`, `pw_class`, `pw_gecos`, `pw_dir`, `pw_shell`),
//! copied with their NUL terminators. A NULL string stays NULL; a NULL input is `EINVAL`.

use core::ffi::{c_char, c_void};
use core::ptr;

use raven_libc_abi::errno::{EINVAL, ENOMEM, Errno};
use raven_libc_abi::structs::Passwd;

/// Deep-copy `pw` into one allocation owned by the caller (`free(3)`).
///
/// # Safety
/// `pw` is NULL or points to a readable `struct passwd` whose non-NULL strings are NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pw_dup(pw: *const Passwd) -> *mut Passwd {
    if pw.is_null() {
        crate::ffi::errno::set(Errno::from_generated(EINVAL));
        return ptr::null_mut();
    }
    // SAFETY: `pw` is non-NULL and the caller guarantees a readable `Passwd` for the call.
    let source = unsafe { &*pw };
    let strings = [
        source.pw_name,
        source.pw_passwd,
        source.pw_class,
        source.pw_gecos,
        source.pw_dir,
        source.pw_shell,
    ];
    let mut total = core::mem::size_of::<Passwd>();
    for string in strings {
        if string.is_null() {
            continue;
        }
        // SAFETY: the caller guarantees a readable NUL-terminated string.
        let bytes = unsafe { crate::ffi::cstr::slice(string.cast::<c_char>()) };
        total = match total.checked_add(bytes.len().saturating_add(1)) {
            Some(total) => total,
            None => {
                crate::ffi::errno::set(Errno::from_generated(ENOMEM));
                return ptr::null_mut();
            }
        };
    }
    // SAFETY: the allocation is `total` bytes and is checked for NULL below.
    let memory = unsafe { crate::malloc::abi_alloc(total) };
    if memory.is_null() {
        crate::ffi::errno::set(Errno::from_generated(ENOMEM));
        return ptr::null_mut();
    }
    let target = memory.cast::<Passwd>();
    // SAFETY: `target` has room for the struct followed by every string.
    unsafe {
        ptr::copy_nonoverlapping(pw, target, 1);
        let mut cursor = memory.add(core::mem::size_of::<Passwd>());
        copy_string(source.pw_name, &mut (*target).pw_name, &mut cursor);
        copy_string(source.pw_passwd, &mut (*target).pw_passwd, &mut cursor);
        copy_string(source.pw_class, &mut (*target).pw_class, &mut cursor);
        copy_string(source.pw_gecos, &mut (*target).pw_gecos, &mut cursor);
        copy_string(source.pw_dir, &mut (*target).pw_dir, &mut cursor);
        copy_string(source.pw_shell, &mut (*target).pw_shell, &mut cursor);
    }
    target
}

/// Copy one string field (including its NUL) after the struct, or leave it NULL.
unsafe fn copy_string(source: *mut c_void, target: &mut *mut c_void, cursor: &mut *mut u8) {
    if source.is_null() {
        *target = ptr::null_mut();
        return;
    }
    // SAFETY: the caller guarantees a readable NUL-terminated string.
    let bytes = unsafe { crate::ffi::cstr::slice(source.cast::<c_char>()) };
    // SAFETY: `cursor` points into the caller's single allocation and has `len + 1` bytes left.
    unsafe {
        ptr::copy_nonoverlapping(source.cast::<u8>(), *cursor, bytes.len().saturating_add(1));
        *target = (*cursor).cast();
        *cursor = (*cursor).add(bytes.len().saturating_add(1));
    }
}
