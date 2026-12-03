// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `getdomainname(2)`: the BSD `<unistd.h>` name, backed by the
//! `sys:kern/domainname` service through the shell platform.

use core::ffi::{c_char, c_int};

/// Copy the NIS domain name into `name`, truncated to the caller buffer.
///
/// # Safety
/// `name` is NULL or points to `len` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getdomainname(name: *mut c_char, len: usize) -> c_int {
    // SAFETY: the caller's buffer contract.
    let buffer = unsafe { crate::ffi::cstr::slice_mut(name, len) };
    crate::ffi::ret::int(
        crate::ffi::platform::global()
            .getdomainname(buffer)
            .map(|()| 0)
            .map_err(|error| raven_libc_abi::errno::Errno(error.0)),
    )
}
