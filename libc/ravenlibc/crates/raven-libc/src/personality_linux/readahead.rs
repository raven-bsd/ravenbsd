// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `readahead(2)`: the Linux-personality prefetch hint.
//!
//! Linux implements `readahead()` as `vfs_fadvise(file, offset, count,
//! POSIX_FADV_WILLNEED)`; the man page returns `0` on success and `-1`/`errno`
//! otherwise, with `EINVAL` for a negative offset and `EBADF` for a descriptor
//! that is not a readable file. Raven has no separate page-cache readahead
//! primitive, so the export delivers the same `WILLNEED` advice to the
//! platform's `posix_fadvise` contract, which is the native VFS hint path and
//! validates the descriptor (bad descriptor, pipe) the same way.

use core::ffi::c_int;

use raven_libc_platform::{Errno, Lock, Platform, SysBackend};

/// Deliver the `WILLNEED` advice for `[offset, offset + count)`.
pub(crate) fn readahead_impl<B: SysBackend, L: Lock>(
    platform: &Platform<B, L>,
    fd: c_int,
    offset: i64,
    count: usize,
) -> c_int {
    if offset < 0 {
        return crate::ffi::ret::platform_int(Err(Errno::EINVAL));
    }
    if count == 0 {
        return 0;
    }
    let len = i64::try_from(count).unwrap_or(i64::MAX);
    crate::ffi::ret::platform_int(
        platform
            .posix_fadvise(
                fd,
                offset,
                len,
                raven_libc_abi::generated::fcntl::POSIX_FADV_WILLNEED,
            )
            .map(|()| 0),
    )
}

/// Advise the kernel that the file range will be needed soon.
///
/// # Safety
/// C ABI scalar arguments.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readahead(fd: c_int, offset: i64, count: usize) -> c_int {
    readahead_impl(crate::ffi::platform::global(), fd, offset, count)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "readahead_ut.rs"]
mod tests;
