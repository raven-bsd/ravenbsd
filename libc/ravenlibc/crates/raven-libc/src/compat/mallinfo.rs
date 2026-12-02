// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mallinfo(3)`: the ten-`int` heap summary.
//!
//! The record is the glibc ABI layout already declared by `<malloc.h>` and
//! modelled by `raven-libc-malloc::compat::Mallinfo` (C49). The values come
//! from the allocator's own arena and free-list counters through
//! `Api::mallinfo`; nothing is guessed or zero-filled. The layout and the
//! `i32` clamping have host tests in the allocator crate.

/// Return the allocator summary in the `int`-wide record.
///
/// # Safety
/// C ABI no arguments.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn mallinfo() -> raven_libc_malloc::compat::Mallinfo {
    crate::malloc::heap::api().mallinfo()
}
