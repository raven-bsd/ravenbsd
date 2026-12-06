// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::{c_char, c_int};

use crate::stdio::va::{List, reader};
use crate::stdio::vprintf::{FloatHook, alloc, errno_text, options};

/// `crypt_checkpass`: no password database primitive in the libc; `-1` with `ENOSYS`.
///
/// # Safety
/// The C crypt_checkpass contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crypt_checkpass(_password: *const c_char, _hash: *const c_char) -> c_int {
    enosys()
}

/// The `asprintf` trampoline target: count, allocate, format again.
///
/// musl `src/stdio/vasprintf.c`: `vasprintf` counts with a cloned `va_list`, allocates
/// `length + 1`, formats again and returns the byte count without the NUL. POSIX leaves
/// `*strp` undefined on failure; this implementation publishes NULL (the FreeBSD shape).
///
/// # Safety
/// The trampoline built `list`; `strp` is writable and `format` is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vasprintf(
    strp: *mut *mut c_char,
    format: *const c_char,
    list: *mut List,
) -> c_int {
    if strp.is_null() {
        return fail(Errno::EINVAL);
    }
    // SAFETY: the caller's writable output pointer.
    unsafe { *strp = core::ptr::null_mut() };
    if format.is_null() {
        return fail(Errno::EINVAL);
    }
    // SAFETY: the caller's format contract and the trampoline's list.
    let format = unsafe { crate::ffi::cstr::slice(format) };
    let mut env = crate::va::CEnv::new(unsafe { reader(list) }, errno_text, alloc);
    let opts = options();
    let bytes = match raven_libc_stdio::vasprintf_core(format, &mut env, &opts, &FloatHook) {
        Ok(bytes) => bytes,
        Err(error) => return crate::ffi::map_fmt::apply(error),
    };
    let len = bytes.len();
    // SAFETY: `abi_alloc` is the shell allocator and `len` is the formatted byte count.
    let ptr = unsafe { crate::malloc::abi_alloc(len) };
    if ptr.is_null() {
        return fail(Errno::ENOMEM);
    }
    // SAFETY: `abi_alloc` returned `len` writable bytes and `bytes` has exactly `len` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, len);
        *strp = ptr.cast::<c_char>();
    }
    // The result length excludes the NUL terminator, as musl and FreeBSD return.
    c_int::try_from(len.saturating_sub(1)).unwrap_or(c_int::MAX)
}
