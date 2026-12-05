// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `futimens(2)`: set both timestamps of the open description; a NULL array means "now".
use core::ffi::c_int;

use raven_libc_abi::structs::Timespec;

use super::utimensat::decode;

/// Set the access and modification times of the open file `fd`.
///
/// # Safety
/// `times` is NULL or points to two readable `struct timespec`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn futimens(fd: c_int, times: *const Timespec) -> c_int {
    let (atime, mtime) = match decode(times) {
        Ok(pair) => pair,
        Err(error) => return crate::compat::k602::fail(error),
    };
    match crate::ffi::platform::global().futimens(fd, atime, mtime) {
        Ok(()) => 0,
        Err(error) => crate::compat::k602::fail(error),
    }
}
