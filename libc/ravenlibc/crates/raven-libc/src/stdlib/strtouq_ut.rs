// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `strtouq` donor cases (FreeBSD `strtoul.c` through Raven's `strtoull`).

#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use super::*;
use core::ffi::c_char;
use core::ptr;

fn text(value: &[u8]) -> *const c_char {
    value.as_ptr().cast()
}

#[test]
fn parses_a_decimal_like_strtoull() {
    let input = b"42\0";
    let mut end = ptr::null_mut();
    // SAFETY: the input is NUL terminated and `end` is writable.
    assert_eq!(unsafe { strtouq(text(input), &mut end, 10) }, 42);
    // SAFETY: `end` points into `input`, at the NUL.
    assert_eq!(unsafe { *end }, 0);
}

#[test]
fn honours_the_base_and_stops_at_the_first_bad_byte() {
    let input = b"0x1fzz\0";
    let mut end = ptr::null_mut();
    // SAFETY: the input is NUL terminated and `end` is writable.
    assert_eq!(unsafe { strtouq(text(input), &mut end, 0) }, 31);
    // SAFETY: `end` points at the first bad byte.
    assert_eq!(unsafe { *end } as u8, b'z');
}

#[test]
fn a_negative_sign_wraps_like_strtoull() {
    let input = b"-1\0";
    let mut end = ptr::null_mut();
    // SAFETY: the input is NUL terminated and `end` is writable.
    assert_eq!(unsafe { strtouq(text(input), &mut end, 10) }, u64::MAX);
}
