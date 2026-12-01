// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `getdtablecount`: the OpenBSD count of descriptors currently held.

use core::ffi::c_int;

use raven_libc_abi::fcntl::F_GETFD;

/// Count the descriptors the process currently holds.
#[unsafe(no_mangle)]
pub extern "C" fn getdtablecount() -> c_int {
    let limit = crate::platform::getdtablesize::getdtablesize();
    let mut count = 0;
    for fd in 0..limit.max(0) {
        if crate::ffi::platform::global().fcntl(fd, F_GETFD, 0).is_ok() {
            count += 1;
        }
    }
    count
}
