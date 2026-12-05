// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `ptrace` is a C-variadic symbol; the kernel has no tracing primitive, so every request
//! reports `ENOSYS` instead of pretending a trace session exists.

use core::ffi::{c_int, c_long, c_void};

use raven_libc_abi::errno::{ENOSYS, Errno};

crate::raven_variadic!(
    prefix: "",
    export: "ptrace",
    target: __raven_va_ptrace,
    named: 1
);

/// The variadic target: the request is the only named argument.
///
/// # Safety
/// The trampoline built `list`; this function does not read it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __raven_va_ptrace(_request: c_int, _list: *mut c_void) -> c_long {
    crate::ffi::errno::set(Errno(ENOSYS as u16));
    -1
}
