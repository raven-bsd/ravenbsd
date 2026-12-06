// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::ffi::c_int;
use core::sync::atomic::{AtomicUsize, Ordering};

/// The loader's lazy `__tls_get_addr`, installed before the program entry.
pub(crate) static LOADER_TLS_RESOLVER: AtomicUsize = AtomicUsize::new(0);

/// `__raven_tls_set_get_addr`: install the loader's lazy TLS resolver.
///
/// The loader calls this once it has loaded and relocated the closure, before the program
/// entry. A static binary has no loader, so the slot stays zero and libc keeps its own DTV
/// lookup.
///
/// # Safety
/// `resolver` is zero or the address of a function with the `__tls_get_addr` C ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __raven_tls_set_get_addr(resolver: usize) {
    LOADER_TLS_RESOLVER.store(resolver, Ordering::Release);
}

/// `fallocate`: no Raven primitive; `posix_fallocate` is the documented `EOPNOTSUPP`.
///
/// # Safety
/// The descriptor is read through the libc table; no pointer arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fallocate(fd: c_int, mode: c_int, offset: i64, len: i64) -> c_int {
    if mode != 0 {
        return unsupported();
    }
    match crate::ffi::platform::global().posix_fallocate(fd, offset, len) {
        Ok(()) => 0,
        Err(error) => fail(error),
    }
}
