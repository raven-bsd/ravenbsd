// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `futimesat` conversion, NULL and forwarding tests.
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

fn path() -> *const c_char {
    b"/tmp/raven-futimesat\0".as_ptr().cast()
}

#[test]
fn a_valid_pair_is_forwarded_with_flags_zero() {
    let times = [value(7, 123_456), value(8, 0)];
    let mut seen = None;
    let code = forward_futimesat(-100, path(), times.as_ptr(), |dirfd, got, ptr, flags| {
        // SAFETY: the wrapper forwards the converted pair on this frame.
        let pair = unsafe { &*ptr.cast::<[Timespec; 2]>() };
        seen = Some((dirfd, got, pair[0], pair[1], flags));
        0
    });
    assert_eq!(code, 0);
    let (dirfd, got, atime, mtime, flags) = seen.expect("forwarded");
    assert_eq!(dirfd, -100);
    assert_eq!(got, path());
    assert_eq!(atime.tv_sec, 7);
    assert_eq!(atime.tv_nsec, 123_456_000);
    assert_eq!(mtime.tv_sec, 8);
    assert_eq!(flags, 0);
}

#[test]
fn a_null_pair_forwards_now() {
    let mut seen = None;
    let code = forward_futimesat(9, path(), core::ptr::null(), |_, _, pointer, _| {
        seen = Some(pointer);
        0
    });
    assert_eq!(code, 0);
    assert_eq!(seen, Some(core::ptr::null()));
}

#[test]
fn a_null_path_is_efault_without_a_call() {
    let times = [value(0, 0), value(0, 0)];
    let mut called = false;
    let code = forward_futimesat(10, core::ptr::null(), times.as_ptr(), |_, _, _, _| {
        called = true;
        0
    });
    assert_eq!(code, -1);
    assert_eq!(crate::ffi::errno::get(), EFAULT);
    assert!(!called, "utimensat called with a null path");
}

#[test]
fn invalid_times_are_einval_before_the_path_check() {
    // FreeBSD kern_utimesat runs getutimes before namei.
    let times = [value(0, 1_000_000), value(0, 0)];
    let mut called = false;
    let code = forward_futimesat(11, core::ptr::null(), times.as_ptr(), |_, _, _, _| {
        called = true;
        0
    });
    assert_eq!(code, -1);
    assert_eq!(crate::ffi::errno::get(), EINVAL);
    assert!(!called, "utimensat called with invalid times");
}

#[test]
fn the_utimensat_result_is_passed_through() {
    let times = [value(0, 0), value(0, 0)];
    let code = forward_futimesat(12, path(), times.as_ptr(), |_, _, _, _| -8);
    assert_eq!(code, -8);
}
