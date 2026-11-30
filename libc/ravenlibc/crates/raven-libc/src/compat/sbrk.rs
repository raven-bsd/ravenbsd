// SPDX-License-Identifier: MIT
// Copyright © 2005-2020 Rich Felker, et al.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: transpiled from musl:src/linux/sbrk.c @
// 7813e9119eb5fe681b6750b8a033a0490bca0941
// The donor file has no per-file header; it is covered by musl/COPYRIGHT
// (lines 1-24). MIT via musl/COPYRIGHT.
//
// Permission is hereby granted, free of charge, to any person obtaining
// a copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to
// permit persons to whom the Software is furnished to do so, subject to
// the following conditions:
//
// The above copyright notice and this permission notice shall be
// included in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
// EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
// IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
// CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
// TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
// SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

//! `sbrk`.
//!
//! The musl contract: the allocator maps with `mmap`, so a nonzero increment
//! is refused with `ENOMEM` and only the zero-increment query reaches the
//! break. Raven's `brk` is the class-B platform primitive (`ENOSYS` until the
//! kernel owns a break), so the query reports that error rather than inventing
//! an address.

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
