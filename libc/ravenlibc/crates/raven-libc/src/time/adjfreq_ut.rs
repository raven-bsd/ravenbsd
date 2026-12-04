// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Unit tests for `adjfreq`.

use super::adjfreq;

#[test]
fn a_null_frequency_reads_the_unadjusted_zero_rate() {
    let mut old = 1234_i64;
    // SAFETY: the test supplies a writable i64.
    let result = unsafe { adjfreq(core::ptr::null(), &mut old) };
    assert_eq!(result, 0);
    assert_eq!(old, 0);
}

#[test]
fn a_rate_outside_the_donor_limit_is_einval() {
    let value = (500_000_000_i64 << 32) + 1;
    // SAFETY: the test supplies a readable i64.
    let result = unsafe { adjfreq(&value, core::ptr::null_mut()) };
    assert_eq!(result, -1);
}

#[test]
fn a_valid_rate_reports_eperm_without_a_kernel_clock_adjustment() {
    let value = 0_i64;
    // SAFETY: the test supplies a readable i64.
    let result = unsafe { adjfreq(&value, core::ptr::null_mut()) };
    assert_eq!(result, -1);
}
