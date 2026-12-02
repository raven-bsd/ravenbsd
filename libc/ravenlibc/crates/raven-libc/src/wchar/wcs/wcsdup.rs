// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2005 Tim J. Robbins.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `wcsdup`: duplicate a wide string.
//!
//! Literal transpilation of FreeBSD `lib/libc/string/wcsdup.c` @
//! 133344405f532bd54ff3629a77d4c4e062f01fdb (BSD-2-Clause).  The donor
//! allocates `(wcslen(s) + 1) * sizeof(wchar_t)` through `malloc` and copies
//! the terminator with `wmemcpy`; the Raven wide-string unit is `u32`, so the
//! byte count is four per unit.  The donor notice is reproduced below; this
//! derived file carries the repository BSD-3-Clause terms.
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions
//! are met:
//! 1. Redistributions of source code must retain the above copyright
//!    notice, this list of conditions and the following disclaimer.
//! 2. Redistributions in binary form must reproduce the above copyright
//!    notice, this list of conditions and the following disclaimer in the
//!    documentation and/or other materials provided with the distribution.
//!
//! THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND
//! ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
//! IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
//! ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
//! FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
//! DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
//! OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
//! HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
//! LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
//! OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
//! SUCH DAMAGE.

/// `wcsdup`: a `malloc`ed copy of `s`, including the NUL terminator.
///
/// # Safety
/// `s` is a NUL-terminated wide string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsdup(s: *const u32) -> *mut u32 {
    if s.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the caller's NUL-terminated string contract.
    let length = unsafe { super::wcslen_impl(s) };
    let units = length.saturating_add(1);
    let bytes = units.saturating_mul(core::mem::size_of::<u32>());
    // SAFETY: the C60 malloc export; the result is released by `free`.
    let copy = unsafe { crate::malloc::abi_alloc(bytes) }.cast::<u32>();
    if copy.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `copy` is writable for `units`; `s` is readable for the same.
    unsafe { super::wmemcpy_impl(copy, s, units) }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::undocumented_unsafe_blocks
)]
#[path = "wcsdup_ut.rs"]
mod tests;
