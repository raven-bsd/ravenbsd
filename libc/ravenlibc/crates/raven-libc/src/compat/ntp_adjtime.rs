// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `adjtimex` and `ntp_adjtime`: the kernel has no time-adjustment primitive (gap PG-17, owner
//! dave), so both report `ENOSYS` like the other unsupported compatibility primitives. Neither
//! reads nor writes the caller's `struct timex`.

use core::ffi::{c_int, c_void};

use raven_libc_abi::errno::Errno;

/// The failing C return with `ENOSYS` in the shell errno cell.
fn unsupported() -> c_int {
    crate::ffi::errno::set(Errno::from_generated(raven_libc_abi::errno::ENOSYS));
    -1
}

/// `adjtimex`: the Linux spelling of the BSD `ntp_adjtime` contract.
///
/// # Safety
/// `timex` is NULL or points to a caller-owned `struct timex`; this shell never dereferences it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adjtimex(_timex: *mut c_void) -> c_int {
    unsupported()
}

/// `ntp_adjtime`: the FreeBSD/NetBSD clock-adjustment contract.
///
/// # Safety
/// `timex` is NULL or points to a caller-owned `struct timex`; this shell never dereferences it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ntp_adjtime(_timex: *mut c_void) -> c_int {
    unsupported()
}

#[cfg(test)]
#[path = "ntp_adjtime_ut.rs"]
mod tests;
