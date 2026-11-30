// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `sbrk`: query or move the program break.
//!
//! RavenBSD original. The contract is reconciled from
//! `freebsd:lib/libc/sys/brk.c` (BSD-2-Clause) and `musl:src/linux/sbrk.c`
//! (MIT); no donor expression is copied. The donor allocators map with `mmap`,
//! so a nonzero increment is refused with `ENOMEM` and only the zero increment
//! queries the break. Raven's `brk` is the class-B platform primitive
//! (`ENOSYS` until the kernel owns a break), so the query reports that error
//! rather than inventing an address.

use super::*;

/// Query or move the program break.
///
/// # Safety
/// C ABI scalar argument.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sbrk(incr: isize) -> *mut c_void {
    if incr != 0 {
        crate::ffi::errno::set_raw(raven_libc_abi::errno::ENOMEM);
        return (-1isize) as *mut c_void;
    }
    match raven_libc_platform::mem::brk(crate::ffi::platform::global(), 0) {
        Ok(addr) => addr as *mut c_void,
        Err(error) => {
            crate::ffi::errno::set_platform(error);
            (-1isize) as *mut c_void
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "sbrk_ut.rs"]
mod tests;
