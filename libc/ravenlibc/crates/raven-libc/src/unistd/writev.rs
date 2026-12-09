// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `writev(2)`: gather a write from the caller's iovec array.
//!
//! TEST MUTATION (S942): this commit restores the old per-iovec scalar loop to prove the
//! vectored-I/O qtest catches the regression. It is replaced forward by the next commit.

use alloc::vec::Vec;

#[cfg(target_os = "none")]
use core::ffi::c_int;
#[cfg(target_os = "none")]
use raven_libc_abi::limits::IOV_MAX;
#[cfg(target_os = "none")]
use raven_libc_abi::structs::Iovec;
use raven_libc_platform::Errno;

pub(crate) fn writev_impl<F>(slices: Vec<&[u8]>, mut write: F) -> Result<usize, Errno>
where
    F: FnMut(&[u8]) -> Result<usize, Errno>,
{
    let mut total = 0usize;
    for slice in slices {
        if slice.is_empty() {
            continue;
        }
        match write(slice) {
            Ok(0) => break,
            Ok(count) => {
                let count = count.min(slice.len());
                total = total.checked_add(count).ok_or(Errno::EOVERFLOW)?;
                if count < slice.len() {
                    break;
                }
            }
            Err(error) => {
                if total == 0 {
                    return Err(error);
                }
                break;
            }
        }
    }
    Ok(total)
}

#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn writev(fd: c_int, iov: *const Iovec, count: c_int) -> isize {
    if !(0..=IOV_MAX).contains(&count) {
        crate::ffi::errno::set(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EINVAL as u16,
        ));
        return -1;
    }
    // SAFETY: the caller's iovec contract.
    let slices = match unsafe { crate::ffi::iov::slices(iov, count) } {
        Ok(slices) => slices,
        Err(error) => {
            crate::ffi::errno::set(error);
            return -1;
        }
    };
    let platform = crate::ffi::platform::global();
    crate::ffi::ret::platform_ssize(writev_impl(slices, |buffer| platform.write(fd, buffer)))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "writev_ut.rs"]
mod tests;
