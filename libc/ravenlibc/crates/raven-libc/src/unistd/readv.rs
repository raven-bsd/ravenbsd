// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `readv(2)`: scatter a read over the caller's iovec array.

#[cfg(target_os = "none")]
use core::ffi::c_int;
#[cfg(target_os = "none")]
use raven_libc_abi::limits::IOV_MAX;
#[cfg(target_os = "none")]
use raven_libc_abi::structs::Iovec;

/// `readv(fd, iov, iovcnt)`.
///
/// The iovec array is validated once and passed to the typed platform vector read, so a pipe
/// read or a record socket receive stays one receive for the whole vector (FreeBSD
/// `kern_readv`).
///
/// # Safety
/// `iov` is NULL with a zero count, or points to `count` initialised entries whose
/// bases are writable for their lengths and do not overlap.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readv(fd: c_int, iov: *const Iovec, count: c_int) -> isize {
    if !(0..=IOV_MAX).contains(&count) {
        crate::ffi::errno::set(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EINVAL as u16,
        ));
        return -1;
    }
    // SAFETY: the caller's iovec contract.
    let mut slices = match unsafe { crate::ffi::iov::slices_mut(iov, count) } {
        Ok(slices) => slices,
        Err(error) => {
            crate::ffi::errno::set(error);
            return -1;
        }
    };
    let platform = crate::ffi::platform::global();
    crate::ffi::ret::platform_ssize(platform.readv(fd, &mut slices))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "readv_ut.rs"]
mod tests;
