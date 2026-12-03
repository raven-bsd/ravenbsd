// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `recallocarray(3)`.
//!
//! The overflow-checked planning and the zero-fill/wipe contract live in
//! `raven-libc-malloc` (`compat/recallocarray.rs`, transpiled from OpenBSD/FreeBSD
//! `lib/libc/stdlib/recallocarray.c`); this file is the missing `<stdlib.h>` C export.

#[cfg(target_os = "none")]
use core::ffi::c_void;

/// Resize a block to `newnmemb * size` bytes, zero-filling growth and wiping the replaced
/// allocation.
///
/// # Safety
/// `pointer` is NULL or a live block from this allocator holding `oldnmemb * size` bytes.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn recallocarray(
    pointer: *mut c_void,
    oldnmemb: usize,
    newnmemb: usize,
    size: usize,
) -> *mut c_void {
    crate::malloc::heap::api().recallocarray(pointer as usize, oldnmemb, newnmemb, size)
        as *mut c_void
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "recallocarray_ut.rs"]
mod tests;
