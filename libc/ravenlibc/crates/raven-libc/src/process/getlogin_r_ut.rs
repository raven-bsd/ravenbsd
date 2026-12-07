// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `getlogin_r` buffer tests (the NetBSD `__getlogin`/`ERANGE` rule).

#![allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::panic)]

use super::*;

#[test]
fn an_empty_name_is_a_one_byte_copy() {
    let mut buffer = [0x7f as c_char; 4];
    assert_eq!(copy_name(b"", buffer.as_mut_ptr(), 0), ERANGE);
    assert_eq!(copy_name(b"", buffer.as_mut_ptr(), 4), 0);
    assert_eq!(buffer[0], 0);
}

#[test]
fn an_exact_buffer_receives_the_name_and_nul() {
    let mut buffer = [0x7f as c_char; 8];
    assert_eq!(copy_name(b"alice", buffer.as_mut_ptr(), 8), 0);
    assert_eq!(
        &buffer[..5],
        &[
            b'a' as c_char,
            b'l' as c_char,
            b'i' as c_char,
            b'c' as c_char,
            b'e' as c_char
        ]
    );
    assert_eq!(buffer[5], 0);
}

#[test]
fn a_short_buffer_is_erange_and_is_not_written() {
    let mut buffer = [0x7f as c_char; 8];
    assert_eq!(copy_name(b"alice", buffer.as_mut_ptr(), 5), ERANGE);
    assert!(buffer.iter().all(|byte| *byte == 0x7f as c_char));
    assert_eq!(copy_name(b"alice", core::ptr::null_mut(), 8), ERANGE);
}
