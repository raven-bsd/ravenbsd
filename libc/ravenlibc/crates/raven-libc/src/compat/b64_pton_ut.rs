// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `b64_pton` tests: the RFC 4648 vectors and the donor buffer rules.

use super::{b64_pton, decode};

fn decoded(input: &[u8], size: usize) -> Option<(usize, Vec<u8>)> {
    let mut output = vec![0u8; size.max(1)];
    let length = decode(input, Some(&mut output))?;
    Some((length, output[..length].to_vec()))
}

#[test]
fn the_rfc_vectors_decode() {
    let cases: &[(&[u8], &[u8])] = &[
        (b"", b""),
        (b"Zg==", b"f"),
        (b"Zm8=", b"fo"),
        (b"Zm9v", b"foo"),
        (b"Zm9vYg==", b"foob"),
        (b"Zm9vYmE=", b"fooba"),
        (b"Zm9vYmFy", b"foobar"),
    ];
    for (input, expected) in cases {
        let (length, output) = decoded(input, expected.len().max(4)).expect("valid vector");
        assert_eq!(length, expected.len());
        assert_eq!(&output, expected);
    }
}

#[test]
fn whitespace_is_skipped_anywhere() {
    let (length, output) = decoded(b" T W\nFu\t", 8).expect("whitespace is legal");
    assert_eq!(length, 3);
    assert_eq!(&output, b"Man");
}

#[test]
fn a_non_base64_character_is_rejected() {
    assert_eq!(decoded(b"TW!u", 8), None);
}

#[test]
fn missing_or_single_padding_is_rejected() {
    assert_eq!(decoded(b"TWE", 8), None);
    assert_eq!(decoded(b"TQ=", 8), None);
}

#[test]
fn nonzero_extra_bits_are_rejected() {
    assert_eq!(decoded(b"TR==", 8), None);
}

#[test]
fn a_short_target_is_rejected() {
    assert_eq!(decoded(b"TWFu", 2), None);
    assert_eq!(decoded(b"TQ==", 1), Some((1, b"M".to_vec())));
}

#[test]
fn a_null_target_only_counts_the_output() {
    assert_eq!(decode(b"TWFu", None), Some(3));
    assert_eq!(decode(b"TQ==", None), Some(1));
    assert_eq!(decode(b"TQ=", None), None);
}

#[test]
fn the_c_entry_rejects_a_null_source() {
    // SAFETY: the null source is the documented rejected input.
    let result = unsafe { b64_pton(core::ptr::null(), core::ptr::null_mut(), 0) };
    assert_eq!(result, -1);
}

#[test]
fn the_c_entry_decodes_a_string() {
    let mut output = [0u8; 8];
    // SAFETY: the source is NUL-terminated and the output has eight bytes.
    let length = unsafe { b64_pton(b"TWFu\0".as_ptr().cast(), output.as_mut_ptr(), output.len()) };
    assert_eq!(length, 3);
    assert_eq!(&output[..3], b"Man");
}
