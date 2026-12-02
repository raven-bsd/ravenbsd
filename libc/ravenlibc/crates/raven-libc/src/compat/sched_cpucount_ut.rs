// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `__sched_cpucount` tests.

use super::__sched_cpucount;

#[test]
fn an_empty_set_counts_zero() {
    let set = [0u8; 8];
    // SAFETY: the array is `size` readable bytes.
    let count = unsafe { __sched_cpucount(0, set.as_ptr().cast()) };
    assert_eq!(count, 0);
}

#[test]
fn a_zeroed_set_counts_zero() {
    let set = [0u8; 8];
    // SAFETY: the array is `size` readable bytes.
    let count = unsafe { __sched_cpucount(set.len(), set.as_ptr().cast()) };
    assert_eq!(count, 0);
}

#[test]
fn set_bits_are_counted() {
    let mut set = [0u8; 8];
    set[0] = 0b0000_0101;
    set[3] = 0b1000_0000;
    // SAFETY: the array is `size` readable bytes.
    let count = unsafe { __sched_cpucount(set.len(), set.as_ptr().cast()) };
    assert_eq!(count, 3);
}

#[test]
fn a_null_set_counts_zero() {
    // SAFETY: a null pointer with size zero is the defined empty set.
    let count = unsafe { __sched_cpucount(0, core::ptr::null()) };
    assert_eq!(count, 0);
}
