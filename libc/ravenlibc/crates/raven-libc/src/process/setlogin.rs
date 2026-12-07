// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `setlogin(3)`.

use core::ffi::{c_char, c_int};

/// `setlogin`.
///
/// The login name is session state owned by the kernel, not a libc global; the
/// shell validates the pointer and forwards the name to the process backend,
/// which issues the native `PROC_SETLOGIN` call. The kernel enforces the donor
/// rules: effective root only (`EPERM`), `MAXLOGNAME` including the NUL
/// (`EINVAL`), and the name is stored in the caller's session.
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
