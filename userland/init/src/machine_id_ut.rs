// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Existing, MACHINE_ID_FILE_LEN, classify, encode, should_generate};

#[test]
fn generated_id_is_32_lowercase_hex_plus_newline() {
    let bytes = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    let encoded = encode(&bytes);
    assert_eq!(encoded.len(), MACHINE_ID_FILE_LEN);
    assert_eq!(&encoded[..32], b"00112233445566778899aabbccddeeff");
    assert_eq!(encoded[32], b'\n');
    assert_eq!(
        classify(&encoded),
        Existing::Valid("00112233445566778899aabbccddeeff")
    );
}

#[test]
fn existing_file_classification_and_generation_policy() {
    assert_eq!(classify(b""), Existing::Empty);
    assert_eq!(classify(b"  \n"), Existing::Empty);
    assert_eq!(
        classify(b"0123456789abcdef0123456789abcdef\n"),
        Existing::Valid("0123456789abcdef0123456789abcdef")
    );
    assert!(matches!(
        classify(b"0123456789abcdef0123456789abcde\n"),
        Existing::Invalid
    ));
    assert!(matches!(
        classify(b"0123456789abcdef0123456789abcdeg\n"),
        Existing::Invalid
    ));
    assert!(matches!(classify(&[0xff]), Existing::Invalid));

    // Only a missing file is generated. Any existing file is preserved.
    assert!(should_generate(None));
    assert!(!should_generate(Some(b"")));
    assert!(!should_generate(Some(b"\n")));
    assert!(!should_generate(Some(
        b"0123456789abcdef0123456789abcdef\n"
    )));
    assert!(!should_generate(Some(b"not-a-machine-id\n")));
}
