// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `fallocate64(3)`.
//!
//! The large-file alias of `fallocate(3)`. Raven's `off_t` is 64-bit on every supported
//! target, so the donor alias forwards the same `(fd, mode, offset, len)` arguments to the
//! platform contract the existing 32-bit `fallocate` export uses, and preserves its errno.

use core::ffi::c_int;

use raven_libc_platform::{Errno, Lock, Platform, SysBackend};

/// Forward the 64-bit alias to the `fallocate` platform contract.
///
/// Mode 0 is the only supported mode; any other mode is `EOPNOTSUPP` before the descriptor
/// is inspected, exactly like the existing 32-bit export. A mode-0 call forwards to
/// [`Platform::posix_fallocate`], which is also `EOPNOTSUPP` until PG-21 supplies a primitive.
pub(crate) fn fallocate64_impl<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: c_int,
    mode: c_int,
    offset: i64,
    len: i64,
) -> c_int {
    if mode != 0 {
        return crate::ffi::ret::platform_int(Err(Errno::EOPNOTSUPP));
    }
    crate::ffi::ret::platform_int(platform.posix_fallocate(fd, offset, len).map(|()| 0))
}

/// Allocate file space with a 64-bit offset.
///
/// # Safety
/// C ABI scalar arguments.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fallocate64(fd: c_int, mode: c_int, offset: i64, len: i64) -> c_int {
    fallocate64_impl(crate::ffi::platform::global(), fd, mode, offset, len)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "fallocate64_ut.rs"]
mod tests;
