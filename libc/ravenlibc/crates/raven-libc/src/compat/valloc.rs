// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `valloc(3)`: page-aligned allocation.
//!
//! Transpiled from `freebsd:lib/libc/gen/valloc.c` @
//! 133344405f532bd54ff3629a77d4c4e062f01fdb (BSD-3-Clause). The donor calls
//! `posix_memalign(&ret, getpagesize(), size)` and returns `NULL` when the
//! alignment request fails. Raven's allocator front end exposes the same
//! page-aligned `memalign`; the page size is the C49 `PAGE_SIZE`, asserted
//! against the platform page size at startup.

/// Allocate `size` bytes at a page boundary.
///
/// # Safety
/// C ABI scalar argument; the returned block is `size` writable bytes or null.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn valloc(size: usize) -> *mut core::ffi::c_void {
    crate::malloc::heap::api().valloc(size) as *mut core::ffi::c_void
}
