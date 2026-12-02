// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `settimeofday(2)`: the BSD/XSI wrapper over the realtime clock write.
//!
//! FreeBSD `lib/libc/sys/settimeofday.c` forwards the `timeval` to the clock write and ignores
//! the obsolete timezone argument. Raven's `CLOCK_SET` syscall is the clock write, so the
//! wrapper validates the microsecond field and calls the same path as `clock_settime`.
use core::ffi::{c_int, c_void};

use raven_libc_abi::errno::Errno;
use raven_libc_abi::structs::{Timespec, Timeval};

/// Set the realtime clock from a `struct timeval`.
///
/// # Safety
/// `tv` is NULL or points to a readable `struct timeval`; `tz` is ignored and may be anything.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn settimeofday(tv: *const c_void, _tz: *const c_void) -> c_int {
    if tv.is_null() {
        return crate::ffi::ret::int(Err(Errno(raven_libc_abi::errno::EFAULT as u16)));
    }
    // SAFETY: the caller's contract says `tv` is a readable struct timeval.
    let value = unsafe { &*tv.cast::<Timeval>() };
    if value.tv_usec < 0 || value.tv_usec >= 1_000_000 {
        return crate::ffi::ret::int(Err(Errno(raven_libc_abi::errno::EINVAL as u16)));
    }
    let timespec = Timespec {
        tv_sec: value.tv_sec,
        tv_nsec: value.tv_usec.saturating_mul(1_000),
    };
    match raven_libc_time::clock::clock_settime(0, &timespec) {
        Ok(()) => 0,
        Err(error) => crate::ffi::ret::int(Err(Errno(error.0))),
    }
}

#[cfg(test)]
#[path = "settimeofday_ut.rs"]
mod tests;
