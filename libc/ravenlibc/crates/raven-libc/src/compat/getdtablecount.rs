// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: derived from openbsd:sys/kern/kern_descrip.c @ 4ce71f2817f675745b0596aaf04de4a122b1cc52
// (userland outcome of the fd_openfd count; Raven exposes no getdtablecount syscall)
//!
//! `getdtablecount`: the OpenBSD count of descriptors currently held.

use core::ffi::c_int;

#[cfg(target_os = "none")]
use raven_libc_abi::fcntl::F_GETFD;

/// Count the descriptors in `0..limit` for which `is_open` is true.
fn count_open<F: FnMut(c_int) -> bool>(limit: c_int, mut is_open: F) -> c_int {
    let mut count = 0;
    for fd in 0..limit.max(0) {
        if is_open(fd) {
            count += 1;
        }
    }
    count
}

/// Count the descriptors the process currently holds.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn getdtablecount() -> c_int {
    let limit = crate::platform::getdtablesize::getdtablesize();
    count_open(limit, |fd| {
        crate::ffi::platform::global().fcntl(fd, F_GETFD, 0).is_ok()
    })
}

#[cfg(test)]
#[path = "getdtablecount_ut.rs"]
mod tests;
