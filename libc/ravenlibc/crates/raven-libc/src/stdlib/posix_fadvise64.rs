// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `posix_fadvise64(3)`.
//!
//! The large-file alias of `posix_fadvise(3)`. It forwards the unchanged 64-bit offset,
//! length and advice to the existing `raven-libc-platform` compat function, so the C
//! return/errno contract is identical to the 32-bit export.

use core::ffi::c_int;

use raven_libc_platform::{Lock, Platform, SysBackend};

/// Forward the 64-bit alias to [`raven_libc_platform::compat::posix_fadvise64`].
pub(crate) fn posix_fadvise64_impl<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: c_int,
    offset: i64,
    len: i64,
    advice: c_int,
) -> c_int {
    crate::ffi::ret::platform_int(
        raven_libc_platform::compat::posix_fadvise64(platform, fd, offset, len, advice).map(|()| 0),
    )
}

/// Advise the kernel about a 64-bit file range.
///
/// # Safety
/// C ABI scalar arguments.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_fadvise64(fd: c_int, offset: i64, len: i64, advice: c_int) -> c_int {
    posix_fadvise64_impl(crate::ffi::platform::global(), fd, offset, len, advice)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "posix_fadvise64_ut.rs"]
mod tests;
