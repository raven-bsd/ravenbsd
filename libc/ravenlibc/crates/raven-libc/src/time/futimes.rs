// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `futimes(2)`.
//!
//! The `timeval` pair is validated and converted exactly as FreeBSD
//! `sys/kern/vfs_syscalls.c:getutimes` does, then forwarded to `futimens`, like the
//! musl `src/legacy/futimes.c` wrapper. A NULL pair means "both times are now"; the
//! "now" is taken by `futimens`/the kernel, never here.
use core::ffi::c_int;

use raven_libc_abi::errno::{EINVAL, Errno};
use raven_libc_abi::structs::{Timespec, Timeval};

/// Convert the caller's two `timeval`s to the `timespec` pair.
///
/// Returns `None` for a NULL pair ("now"). FreeBSD `getutimes` accepts any `tv_sec`
/// and rejects `tv_usec` outside `0..1_000_000` with `EINVAL`; this port keeps that
/// range and the exact `tv_usec * 1000` conversion.
pub(crate) fn timespecs(times: *const Timeval) -> Result<Option<[Timespec; 2]>, Errno> {
    if times.is_null() {
        return Ok(None);
    }
    // SAFETY: the C contract for futimes/futimesat supplies two readable timevals.
    let values = unsafe { &*times.cast::<[Timeval; 2]>() };
    let mut converted = [Timespec::ZERO; 2];
    for (slot, value) in converted.iter_mut().zip(values.iter()) {
        if !(0..1_000_000).contains(&value.tv_usec) {
            return Err(Errno(EINVAL as u16));
        }
        *slot = Timespec {
            tv_sec: value.tv_sec,
            tv_nsec: value.tv_usec.saturating_mul(1_000),
        };
    }
    Ok(Some(converted))
}

/// Forward the converted pair to the `futimens` entry point.
///
/// `set` is the real `futimens` export; the unit test supplies a fake that records
/// the forwarded descriptor and pair.
fn forward_futimes(
    fd: c_int,
    times: *const Timeval,
    set: impl FnOnce(c_int, *const Timespec) -> c_int,
) -> c_int {
    match timespecs(times) {
        Ok(Some(converted)) => set(fd, converted.as_ptr()),
        Ok(None) => set(fd, core::ptr::null()),
        Err(error) => crate::ffi::ret::int(Err(error)),
    }
}

/// Set the access and modification times of the open file `fd`.
///
/// # Safety
/// `times` is NULL or points to two readable `struct timeval`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn futimes(fd: c_int, times: *const Timeval) -> c_int {
    forward_futimes(fd, times, |fd, times| {
        // SAFETY: `times` is NULL or the converted pair on this frame.
        unsafe { crate::platform::futimens::futimens(fd, times.cast()) }
    })
}

#[cfg(test)]
#[path = "futimes_ut.rs"]
mod tests;
