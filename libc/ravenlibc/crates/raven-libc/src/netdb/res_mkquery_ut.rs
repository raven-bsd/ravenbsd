// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Unit tests for the C `res_mkquery` entry.

use super::res_mkquery;

#[test]
fn a_null_name_is_rejected() {
    let mut buffer = [0u8; 512];
    let result = unsafe {
        res_mkquery(
            0,
            core::ptr::null(),
            1,
            1,
            core::ptr::null(),
            0,
            core::ptr::null(),
            buffer.as_mut_ptr(),
            i32::try_from(buffer.len()).expect("length"),
        )
    };
    assert_eq!(result, -1);
}

#[test]
fn a_zero_length_buffer_is_rejected() {
    let name = b"example.org\0";
    let mut buffer = 0u8;
    let result = unsafe {
        res_mkquery(
            0,
            name.as_ptr().cast(),
            1,
            1,
            core::ptr::null(),
            0,
            core::ptr::null(),
            &mut buffer,
            0,
        )
    };
    assert_eq!(result, -1);
}

#[test]
fn a_query_is_built_for_a_name() {
    let name = b"example.org\0";
    let mut buffer = [0u8; 512];
    let length = unsafe {
        res_mkquery(
            0,
            name.as_ptr().cast(),
            1,
            1,
            core::ptr::null(),
            0,
            core::ptr::null(),
            buffer.as_mut_ptr(),
            i32::try_from(buffer.len()).expect("length"),
        )
    };
    assert_eq!(length, 29);
    assert_eq!(buffer.get(4..6), Some(&[1u8, 0]));
    assert_eq!(buffer.get(12..20), Some(b"\x07example"));
}
