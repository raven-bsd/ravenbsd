// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `setlogin(3)`.

use core::ffi::{c_char, c_int};

/// `setlogin`.
///
/// The login name is session state owned by the process backend, not a libc
/// global; the shell validates the pointer and forwards the name. The current
/// backend reports `ENOSYS` (there is no setlogin syscall yet and `getlogin` is
/// already `ENXIO` per PG-56), so success is never fabricated.
///
/// # Safety
/// `name` is NULL or NUL terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setlogin(name: *const c_char) -> c_int {
    if name.is_null() {
        crate::ffi::errno::set(raven_libc_abi::errno::Errno::from_generated(
            raven_libc_abi::errno::EINVAL,
        ));
        return -1;
    }
    // SAFETY: the caller's NUL-terminated name.
    let name = unsafe { crate::ffi::cstr::slice(name) };
    match crate::ffi::map_proc::setlogin(&crate::ffi::procbackend::backend(), name) {
        Ok(()) => 0,
        Err(error) => {
            crate::ffi::errno::set(crate::ffi::map_proc::error(error));
            -1
        }
    }
}
