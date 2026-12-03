// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `malloc_trim(3)`.
//!
//! RavenBSD: the allocator already exposes the trim operation in
//! `raven_libc_malloc::Api::malloc_trim`; this is the C entry point only.
/// Release the allocator's free pages; `pad` is accepted and unused.
#[unsafe(no_mangle)]
pub extern "C" fn malloc_trim(pad: usize) -> core::ffi::c_int {
    crate::malloc::heap::api().malloc_trim(pad)
}

#[cfg(test)]
#[path = "malloc_trim_ut.rs"]
mod tests;
