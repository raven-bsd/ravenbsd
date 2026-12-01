// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `klogctl`: the sys/klog.h C surface. The kernel ring buffer is not exposed
//! through this process ABI, so the call reports `ENOSYS`.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::{ENOSYS, Errno};

/// `klogctl`: report the unavailable kernel log primitive.
///
/// # Safety
/// The buffer is never touched by this unsupported path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn klogctl(_type: c_int, _buf: *mut c_char, _len: c_int) -> c_int {
    crate::ffi::ret::int(Err(Errno(ENOSYS as u16)))
}
