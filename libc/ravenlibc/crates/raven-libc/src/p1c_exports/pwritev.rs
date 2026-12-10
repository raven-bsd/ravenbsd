// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `pwritev`.

use super::*;

/// Vector write at an explicit offset.
///
/// # Safety
/// `iovs` has `count` readable iovec records.
#[cfg_attr(target_os = "none", unsafe(no_mangle))]
pub unsafe extern "C" fn pwritev(
    fd: c_int,
    iovs: *const Iovec,
    count: c_int,
    offset: i64,
) -> isize {
    if !(0..=raven_libc_abi::limits::IOV_MAX).contains(&count) {
        crate::ffi::errno::set(raven_libc_abi::errno::Errno(
            raven_libc_abi::errno::EINVAL as u16,
        ));
        return -1;
    }
    // SAFETY: the caller supplied `count` readable iovec records.
    let bufs = match unsafe { crate::ffi::iov::slices(iovs, count) } {
        Ok(bufs) => bufs,
        Err(error) => {
            crate::ffi::errno::set(error);
            return -1;
        }
    };
    ssize(raven_libc_platform::compat::pwritev(
        global(),
        fd,
        &bufs,
        offset,
    ))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "pwritev_ut.rs"]
mod tests;
