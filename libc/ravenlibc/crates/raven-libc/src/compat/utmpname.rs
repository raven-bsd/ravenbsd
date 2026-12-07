// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `utmpname(3)`: select the legacy utmp database path.
//!
//! Transpiled from NetBSD `lib/libc/gen/utmp.c`
//! (`netbsd=36eddebcc36cb0775aa2962005b9c05419a6ff01`): the name must fit
//! `MAXPATHLEN` and must not end in `x` (that spelling is the utmpx database);
//! the selection closes the current stream and returns 1, otherwise 0. The
//! utmp backend itself is the established stub that reports no entries; this
//! records the caller's selected path for the backend.

use core::ffi::{c_char, c_int};

/// `MAXPATHLEN`.
const MAXPATHLEN: usize = 1024;

static mut UTFILE: [u8; MAXPATHLEN] = [0; MAXPATHLEN];
static mut UTFILE_LEN: usize = 0;

/// `utmpname`.
///
/// # Safety
/// `file` is NULL or a NUL-terminated path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn utmpname(file: *const c_char) -> c_int {
    if file.is_null() {
        return 0;
    }
    // SAFETY: the caller's NUL-terminated string.
    let name = unsafe { crate::ffi::cstr::slice(file) };
    if name.is_empty() || name.len() >= MAXPATHLEN || name[name.len() - 1] == b'x' {
        return 0;
    }
    // SAFETY: one process-wide selection buffer; single-threaded until C57.
    unsafe {
        let buffer = &mut *(&raw mut UTFILE);
        buffer[..name.len()].copy_from_slice(name);
        buffer[name.len()] = 0;
        UTFILE_LEN = name.len();
    }
    raven_libc_compat::utmpx::endutent();
    1
}

/// The selected path, without the NUL (used by a future real utmp backend).
#[must_use]
pub fn selected_utmp_file() -> &'static [u8] {
    // SAFETY: the buffer and length are written only by `utmpname`.
    unsafe { core::slice::from_raw_parts((&raw const UTFILE).cast::<u8>(), UTFILE_LEN) }
}
