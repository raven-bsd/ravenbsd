// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `tmpnam_r` buffer contract.

#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use super::*;
use core::ffi::c_char;

#[test]
fn a_null_buffer_returns_null() {
    // SAFETY: a null buffer is the documented failure case.
    assert!(unsafe { tmpnam_r(core::ptr::null_mut()) }.is_null());
}

#[test]
fn a_caller_buffer_receives_the_tmp_prefix() {
    let mut buffer = [0 as c_char; 64];
    // SAFETY: the buffer has room for the name and its NUL.
    let result = unsafe { tmpnam_r(buffer.as_mut_ptr()) };
    assert_eq!(result, buffer.as_mut_ptr());
    assert_eq!(buffer[0] as u8, b'/');
    assert_eq!(buffer[1] as u8, b't');
    assert_eq!(buffer[2] as u8, b'm');
    assert_eq!(buffer[3] as u8, b'p');
    assert_eq!(buffer[4] as u8, b'/');
}
