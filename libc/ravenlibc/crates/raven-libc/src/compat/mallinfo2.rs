// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `mallinfo2(3)`: the `size_t`-wide heap summary.
//!
//! The wide companion of `mallinfo`: same ten fields, `size_t` instead of
//! `int`, declared by `<malloc.h>` and modelled by
//! `raven-libc-malloc::compat::Mallinfo2` (C49). The values are the
//! allocator's real arena and free-list counters from `Api::mallinfo2`.

/// Return the allocator summary in the `size_t`-wide record.
///
/// # Safety
/// C ABI no arguments.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "C" fn mallinfo2() -> raven_libc_malloc::compat::Mallinfo2 {
    crate::malloc::heap::api().mallinfo2()
}
