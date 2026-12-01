// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `__sched_cpucount`: the glibc spelling of `CPU_COUNT_S` over a `cpu_set_t` byte array.

use core::ffi::c_int;

/// `__sched_cpucount`: count the set bits in `size` bytes of `set`.
///
/// # Safety
/// `set` is NULL or readable for `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __sched_cpucount(size: usize, set: *const u8) -> c_int {
    if set.is_null() {
        return 0;
    }
    // SAFETY: the caller supplies `size` readable bytes, per the cpu_set_t contract.
    let bytes = unsafe { core::slice::from_raw_parts(set, size) };
    bytes.iter().map(|byte| byte.count_ones() as c_int).sum()
}
