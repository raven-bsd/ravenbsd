// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `reboot`: the sys/reboot.h C surface. The kernel power operation is not
//! exposed through this process ABI, so the call reports `ENOSYS`.

use core::ffi::c_int;

use raven_libc_abi::errno::{ENOSYS, Errno};

/// `reboot`: report the unavailable kernel power primitive.
#[unsafe(no_mangle)]
pub extern "C" fn reboot(_howto: c_int) -> c_int {
    crate::ffi::ret::int(Err(Errno(ENOSYS as u16)))
}
