// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: `__sched_cpucount` C-ABI export. Ported from
// `musl:src/sched/sched_cpucount.c` @ 7813e9119eb5fe681b6750b8a033a0490bca0941
// (MIT, musl/COPYRIGHT). The donor counts set bits in the caller's cpu_set_t
// byte range; Raven keeps the same unsigned-byte scan and returns the count.
//! `__sched_cpucount` C-ABI export.

/// `__sched_cpucount`: count the set bits in a `cpu_set_t` of `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __sched_cpucount(
    size: usize,
    set: *const core::ffi::c_void,
) -> core::ffi::c_int {
    if set.is_null() || size == 0 {
        return 0;
    }
    // SAFETY: the caller owns `size` readable bytes at `set`, which is the
    // cpu_set_t contract of the CPU_COUNT macro.
    let bytes = unsafe { core::slice::from_raw_parts(set.cast::<u8>(), size) };
    let mut count = 0;
    for byte in bytes {
        count += i32::from(byte.count_ones() as u8);
    }
    count
}

#[cfg(test)]
#[path = "sched_cpucount_ut.rs"]
mod tests;
