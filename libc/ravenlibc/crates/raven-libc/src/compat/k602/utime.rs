// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::{c_char, c_int, c_void};

/// `utime`: set both file timestamps through the real `OP_UTIMENS` path.
///
/// # Safety
/// `path` is NUL-terminated; `times` is NULL or a readable `struct utimbuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn utime(path: *const c_char, times: *const Utimbuf) -> c_int {
    if path.is_null() {
        return fail(Errno::EFAULT);
    }
    // SAFETY: the caller's NUL-terminated path.
    let path = unsafe { crate::ffi::cstr::slice(path) };
    let (atime, mtime) = if times.is_null() {
        (None, None)
    } else {
        // SAFETY: the caller's readable utimbuf.
        let value = unsafe { &*times };
        (Some(value.actime), Some(value.modtime))
    };
    match crate::ffi::platform::global().utime(path, atime, mtime) {
        Ok(()) => 0,
        Err(error) => fail(error),
    }
}

/// `__assert_fail`: the C assert hook aborts the process.
///
/// # Safety
/// The C assert contract; the function never returns.
#[unsafe(no_mangle)]
pub extern "C" fn __assert_fail(
    _assertion: *const c_char,
    _file: *const c_char,
    _line: u32,
    _function: *const c_char,
) -> ! {
    crate::stdlib::abort::abort()
}

/// `_doprnt`: the historical `vfprintf` spelling.
///
/// # Safety
/// `file` is a FILE from this libc; `format` is NUL-terminated; `list` is the trampoline list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _doprnt(
    format: *const c_char,
    list: *mut c_void,
    file: *mut c_void,
) -> c_int {
    // SAFETY: the caller's C varargs contract.
    unsafe { crate::stdio::vfprintf::vfprintf(file, format, list.cast()) }
}

/// `setfsuid`: the kernel has no per-process fsuid primitive; refuse rather than change ids.
#[unsafe(no_mangle)]
pub extern "C" fn setfsuid(_fsuid: u32) -> u32 {
    crate::ffi::errno::set_raw(38);
    u32::MAX
}

#[cfg(test)]
#[path = "utime_ut.rs"]
mod tests;
