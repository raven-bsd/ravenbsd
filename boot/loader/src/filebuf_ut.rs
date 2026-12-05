// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn full_read_fills_the_file_and_zeroes_the_page_tail() {
    let mut buffer = vec![0xAA; 16];
    let result = read_exact_padded(&mut buffer, 10, |destination| {
        assert_eq!(destination.len(), 10);
        destination.copy_from_slice(b"0123456789");
        Ok(10)
    });
    assert_eq!(result, Ok(()));
    assert_eq!(&buffer[..10], b"0123456789");
    assert!(buffer[10..].iter().all(|byte| *byte == 0));
}

#[test]
fn short_read_is_rejected() {
    let mut buffer = vec![0xAA; 16];
    let result = read_exact_padded(&mut buffer, 10, |destination| {
        destination[..3].copy_from_slice(b"012");
        Ok(3)
    });
    assert_eq!(result, Err(String::from("read 3 of 10 bytes")));
}

#[test]
fn length_beyond_the_page_buffer_is_rejected() {
    let mut buffer = vec![0u8; 8];
    let result = read_exact_padded(&mut buffer, 9, |_| Ok(9));
    assert!(result.is_err());
}

#[test]
fn reader_receives_only_the_file_length() {
    let mut buffer = vec![0u8; 16];
    let mut seen = 0usize;
    let result = read_exact_padded(&mut buffer, 4, |destination| {
        seen = destination.len();
        Ok(4)
    });
    assert_eq!(result, Ok(()));
    assert_eq!(seen, 4);
}
