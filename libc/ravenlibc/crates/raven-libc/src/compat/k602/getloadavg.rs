// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::{c_int, c_void};

/// `getloadavg`: no load-average primitive; `-1` with `ENOSYS`.
///
/// # Safety
/// The caller provides up to `nelem` writable doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getloadavg(_loadavg: *mut f64, _nelem: c_int) -> c_int {
    enosys()
}

/// `getrandom`: the real platform entropy path.
///
/// # Safety
/// `buf`/`buflen` follow the C getrandom contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getrandom(buf: *mut c_void, buflen: usize, flags: u32) -> isize {
    if buf.is_null() {
        return fail(Errno::EFAULT) as isize;
    }
    // SAFETY: the caller's writable buffer.
    let out = unsafe { core::slice::from_raw_parts_mut(buf.cast::<u8>(), buflen) };
    match raven_libc_platform::random::getrandom(crate::ffi::platform::global(), out, flags) {
        Ok(count) => isize::try_from(count).unwrap_or(isize::MAX),
        Err(error) => fail(error) as isize,
    }
}

/// `flock`: no Raven advisory-lock primitive.
///
/// # Safety
/// The descriptor is read through the libc table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn flock(_fd: c_int, _operation: c_int) -> c_int {
    enosys()
}

/// `__fseterr`: set the FILE error indicator through the real stdio glue.
///
/// # Safety
/// `file` is a FILE from this libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __fseterr(file: *mut c_void) {
    // SAFETY: the caller's FILE contract.
    let file: &raven_libc_stdio::File<crate::ffi::env::ShellEnv> =
        raven_libc_stdio::file_from_ptr(file.cast());
    raven_libc_stdio::ext::__fseterr(file);
}
