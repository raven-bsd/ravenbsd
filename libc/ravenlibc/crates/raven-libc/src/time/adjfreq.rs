// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `adjfreq(2)`.
//!
//! RavenBSD port of the OpenBSD syscall contract (`sys/kern/kern_time.c`, `sys_adjfreq`,
//! revision `4ce71f2817f675745b0596aaf04de4a122b1cc52`, BSD-3-Clause): a non-NULL
//! `freq` is a rate in nanoseconds per second shifted left 32 bits, and `oldfreq`
//! receives the current rate. The frequency is limited to +/-500000 ppm.
//!
//! The Raven kernel has no `CLOCK_ADJ` primitive, so a valid rate change reports
//! `EPERM`, the same failing result the read-only clock path in `clock_nanosleep`
//! reports. No rate is stored locally; `oldfreq` reads the unadjusted base rate of
//! zero.

use core::ffi::{c_int, c_longlong};

use raven_libc_abi::errno::{EINVAL, EPERM, Errno};

/// Donor `ADJFREQ_MAX`: 500000 ppm as nanoseconds per second, shifted left 32 bits.
const ADJFREQ_MAX: i64 = 500_000_000_i64 << 32;

/// `adjfreq`.
///
/// # Safety
/// `freq` is NULL or points to a readable `int64_t`; `oldfreq` is NULL or points to
/// a writable `int64_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adjfreq(freq: *const c_longlong, oldfreq: *mut c_longlong) -> c_int {
    if !freq.is_null() {
        // SAFETY: the caller supplies a readable `int64_t` for this call.
        let value = unsafe { *freq };
        if !(-ADJFREQ_MAX..=ADJFREQ_MAX).contains(&value) {
            return crate::ffi::ret::int(Err(Errno(EINVAL as u16)));
        }
        // No CLOCK_ADJ primitive; the platform clock write path reports EPERM too.
        return crate::ffi::ret::int(Err(Errno(EPERM as u16)));
    }
    if !oldfreq.is_null() {
        // SAFETY: the caller supplies a writable `int64_t`; the base rate is never adjusted.
        unsafe { *oldfreq = 0 };
    }
    0
}

#[cfg(test)]
#[path = "adjfreq_ut.rs"]
mod tests;
