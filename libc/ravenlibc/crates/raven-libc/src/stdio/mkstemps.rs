// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mkstemps`: create a unique temporary file, keeping a caller suffix.
//!
//! The algorithm lives in `raven_libc_stdio::mkstemps` (transpiled from the FreeBSD
//! `lib/libc/stdio/mktemp.c` `_gettemp` with `slen`); this file owns the C pointer
//! contract, the `PATH_MAX` check and the `errno` writes.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::Errno;
use raven_libc_abi::generated::errno::{EINVAL, ENAMETOOLONG};
use raven_libc_abi::generated::limits::PATH_MAX;
use raven_libc_stdio::Fail;

use crate::stdio::streams::streams;

/// `mkstemps`: replace the trailing `X` run before a caller suffix with random characters
/// and open the result with `O_RDWR|O_CREAT|O_EXCL` and mode `0600`.
///
/// A negative `suffix_len`, a suffix containing `/`, or a template that is all suffix is
/// `EINVAL`; a template at or over `PATH_MAX` is `ENAMETOOLONG`.
///
/// # Safety
/// `template` is a writable NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkstemps(template: *mut c_char, suffix_len: c_int) -> c_int {
    if template.is_null() || suffix_len < 0 {
        crate::ffi::errno::set(Errno(EINVAL as u16));
        return -1;
    }
    let Ok(suffix_len) = usize::try_from(suffix_len) else {
        crate::ffi::errno::set(Errno(EINVAL as u16));
        return -1;
    };
    let mut length = 0usize;
    // SAFETY: the caller's NUL-terminated string.
    while unsafe { *template.add(length) } != 0 {
        length = length.saturating_add(1);
    }
    if length >= usize::try_from(PATH_MAX).unwrap_or(usize::MAX) {
        crate::ffi::errno::set(Errno(ENAMETOOLONG as u16));
        return -1;
    }
    // SAFETY: the caller's writable string; the slice excludes the NUL.
    let bytes = unsafe { core::slice::from_raw_parts_mut(template.cast::<u8>(), length) };
    match raven_libc_stdio::mkstemps::mkstemps(streams().state(), bytes, suffix_len) {
        Ok(descriptor) => descriptor,
        Err(Fail::Errno(error)) => {
            crate::ffi::errno::set(error);
            -1
        }
        Err(_) => {
            crate::ffi::errno::set(Errno(EINVAL as u16));
            -1
        }
    }
}
