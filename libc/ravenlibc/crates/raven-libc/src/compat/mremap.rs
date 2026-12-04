// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `mremap`: the Linux remap extension over the platform's class-B memory seam.
//!
//! Raven has no page-granular remap primitive (PG-13). The platform function
//! documents that limitation and returns `ENOMEM`; the C contract reports that
//! as `MAP_FAILED`, so callers such as LuaJIT's allocator take their existing
//! munmap fallback. The prototype is variadic in `<sys/mman.h>`; the fifth
//! argument (the desired address) is only meaningful for an implementation
//! that can honour it, and this one cannot.

use core::ffi::{c_int, c_void};

/// `MAP_FAILED`.
const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

/// Resize or move a mapping.
///
/// # Safety
/// `old_address`/`old_size` name the caller's mapping.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn mremap(
    old_address: *mut c_void,
    old_size: usize,
    new_size: usize,
    flags: c_int,
) -> *mut c_void {
    match raven_libc_platform::mem::mremap(
        crate::ffi::platform::global(),
        old_address as usize,
        old_size,
        new_size,
        flags,
    ) {
        Ok(address) => address as *mut c_void,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            MAP_FAILED
        }
    }
}
