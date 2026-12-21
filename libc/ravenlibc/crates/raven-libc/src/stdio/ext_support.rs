// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Shared failure handling for the `<stdio_ext.h>` C-ABI exports.

use core::ffi::c_int;

use raven_libc_abi::errno::Errno;
pub(crate) fn bad_stream() -> c_int {
    crate::ffi::errno::set(Errno::from_generated(raven_libc_abi::errno::EINVAL));
    -1
}
