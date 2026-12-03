// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

#[test]
fn a_query_zeroes_olddelta_and_returns_zero() {
    let mut old = Timeval {
        tv_sec: 9,
        tv_usec: 9,
    };
    // SAFETY: `old` is a writable `struct timeval` and `delta` is NULL.
    let rc = unsafe { adjtime(core::ptr::null(), &mut old) };
    assert_eq!(rc, 0);
    assert_eq!((old.tv_sec, old.tv_usec), (0, 0));
}

#[test]
fn a_request_reports_eperm_without_touching_olddelta() {
    let delta = Timeval {
        tv_sec: 1,
        tv_usec: 0,
    };
    // SAFETY: `delta` is readable and `olddelta` is NULL.
    let rc = unsafe { adjtime(&delta, core::ptr::null_mut()) };
    assert_eq!(rc, -1);
}
