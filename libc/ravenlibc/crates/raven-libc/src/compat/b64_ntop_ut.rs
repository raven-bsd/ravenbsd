// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `b64_ntop` tests: the RFC 4648 vectors and the donor buffer rules.

use super::b64_ntop;

fn encode(input: &[u8], target_size: usize) -> (i32, Vec<u8>) {
    let mut output = vec![0i8; target_size.max(1)];
    // SAFETY: the input slice is readable and the output is target_size bytes.
    let length = unsafe {
        b64_ntop(
            input.as_ptr(),
            input.len(),
            output.as_mut_ptr(),
            target_size,
        )
    };
    (length, output.iter().map(|byte| *byte as u8).collect())
}

#[test]
fn the_rfc_vectors_encode() {
    let cases: &[(&[u8], &str)] = &[
        (b"", ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"fooba", "Zm9vYmE="),
        (b"foobar", "Zm9vYmFy"),
    ];
    for (input, expected) in cases {
        let (length, output) = encode(input, 16);
        assert_eq!(length, expected.len() as i32, "{expected}");
        assert_eq!(&output[..expected.len()], expected.as_bytes(), "{expected}");
        assert_eq!(output[expected.len()], 0, "NUL terminator for {expected}");
    }
}

#[test]
fn a_target_without_room_for_the_nul_is_rejected() {
    let (length, _) = encode(b"foo", 4);
    assert_eq!(length, -1);
}

#[test]
fn an_exact_target_is_accepted() {
    let (length, output) = encode(b"foo", 5);
    assert_eq!(length, 4);
    assert_eq!(&output[..4], b"Zm9v");
    assert_eq!(output[4], 0);
}

#[test]
fn null_pointers_are_rejected() {
    let mut output = [0i8; 8];
    // SAFETY: the null source is rejected before any read.
    assert_eq!(
        unsafe { b64_ntop(core::ptr::null(), 1, output.as_mut_ptr(), output.len()) },
        -1
    );
    // SAFETY: the null target is rejected before any write.
    assert_eq!(
        unsafe { b64_ntop(b"x".as_ptr(), 1, core::ptr::null_mut(), 8) },
        -1
    );
}
