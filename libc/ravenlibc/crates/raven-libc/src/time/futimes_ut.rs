// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `futimes` conversion, NULL and forwarding tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use super::*;
use raven_libc_abi::errno::EINVAL;

fn value(sec: i64, usec: i64) -> Timeval {
    Timeval {
        tv_sec: sec,
        tv_usec: usec,
    }
}

#[test]
fn a_valid_pair_is_converted_to_nanoseconds() {
    let times = [value(7, 123_456), value(8, 1)];
    let mut seen = None;
    let code = forward_futimes(3, times.as_ptr(), |fd, pointer| {
        // SAFETY: the wrapper forwards the converted pair on this frame.
        let pair = unsafe { &*pointer.cast::<[Timespec; 2]>() };
        seen = Some((fd, pair[0], pair[1]));
        0
    });
    assert_eq!(code, 0);
    let (fd, atime, mtime) = seen.expect("forwarded");
    assert_eq!(fd, 3);
    assert_eq!(atime.tv_sec, 7);
    assert_eq!(atime.tv_nsec, 123_456_000);
    assert_eq!(mtime.tv_sec, 8);
    assert_eq!(mtime.tv_nsec, 1_000);
}

#[test]
fn a_null_pair_forwards_now() {
    let mut seen = None;
    let code = forward_futimes(4, core::ptr::null(), |fd, pointer| {
        seen = Some((fd, pointer));
        0
    });
    assert_eq!(code, 0);
    assert_eq!(seen, Some((4, core::ptr::null())));
}

#[test]
fn an_out_of_range_microsecond_is_einval_without_a_call() {
    for usec in [1_000_000, -1] {
        let times = [value(0, usec), value(0, 0)];
        let mut called = false;
        let code = forward_futimes(5, times.as_ptr(), |_, _| {
            called = true;
            0
        });
        assert_eq!(code, -1);
        assert_eq!(crate::ffi::errno::get(), EINVAL);
        assert!(!called, "futimens called with an invalid timeval");
    }
}

#[test]
fn a_negative_second_is_a_valid_time() {
    let times = [value(-1, 0), value(-2, 500_000)];
    let mut seen = None;
    let code = forward_futimes(6, times.as_ptr(), |_, pointer| {
        // SAFETY: the wrapper forwards the converted pair on this frame.
        seen = Some(unsafe { *pointer.cast::<[Timespec; 2]>() });
        0
    });
    assert_eq!(code, 0);
    assert_eq!(seen.expect("forwarded")[0].tv_sec, -1);
}

#[test]
fn the_futimens_result_is_passed_through() {
    let times = [value(0, 0), value(0, 0)];
    let code = forward_futimes(7, times.as_ptr(), |_, _| -9);
    assert_eq!(code, -9);
}
