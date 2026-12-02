// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Shared failure handling for the `<stdio_ext.h>` C-ABI exports.

use core::ffi::c_int;

use raven_libc_abi::errno::Errno;
use raven_libc_stdio::{Fail, R};

pub(crate) fn unit(result: R<()>) -> c_int {
    match result {
        Ok(()) => 0,
        Err(error) => {
            if let Some(value) = error.errno() {
                crate::ffi::errno::set(value);
            }
            -1
        }
    }
}

pub(crate) fn bad_stream() -> c_int {
    crate::ffi::errno::set(Errno::from_generated(raven_libc_abi::errno::EINVAL));
    -1
}
