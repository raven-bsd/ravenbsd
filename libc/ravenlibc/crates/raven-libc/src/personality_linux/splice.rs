// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `splice(2)`: the userspace pipe loop of the `sendfile`/`copy_file_range` family.
use core::ffi::{c_int, c_uint};

use crate::personality_common::{RealFiles, ret_ssize};

/// `splice`.
///
/// # Safety
/// `off_in` and `off_out` are NULL or point to readable/writable `off_t` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn splice(
    fd_in: c_int,
    off_in: *mut i64,
    fd_out: c_int,
    off_out: *mut i64,
    len: usize,
    flags: c_uint,
) -> isize {
    let mut value_in = if off_in.is_null() {
        None
    } else {
        // SAFETY: the caller's offset contract.
        Some(unsafe { core::ptr::read_unaligned(off_in) })
    };
    let mut value_out = if off_out.is_null() {
        None
    } else {
        // SAFETY: the caller's offset contract.
        Some(unsafe { core::ptr::read_unaligned(off_out) })
    };
    let result = raven_libc_personality_linux::sendfile::splice(
        &mut RealFiles,
        fd_in,
        value_in.as_mut(),
        fd_out,
        value_out.as_mut(),
        len,
        flags,
    );
    if let (Some(position), false) = (value_in, off_in.is_null()) {
        // SAFETY: the caller granted one writable off_t.
        unsafe { core::ptr::write_unaligned(off_in, position) };
    }
    if let (Some(position), false) = (value_out, off_out.is_null()) {
        // SAFETY: the caller granted one writable off_t.
        unsafe { core::ptr::write_unaligned(off_out, position) };
    }
    ret_ssize(result)
}
