// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the `PROC_EXEC` request decoder (S752-4a, AT_RAVEN_CWD).

use super::*;

fn base_request(flags: u64) -> [u8; REQUEST_BYTES] {
    let mut bytes = [0u8; REQUEST_BYTES];
    bytes[0..8].copy_from_slice(&0x1000u64.to_le_bytes());
    bytes[8..16].copy_from_slice(&0x200u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&0x3000u64.to_le_bytes());
    bytes[24..32].copy_from_slice(&5u64.to_le_bytes());
    bytes[72..80].copy_from_slice(&2u64.to_le_bytes());
    bytes[80..88].copy_from_slice(&flags.to_le_bytes());
    bytes
}

#[test]
fn a_legacy_request_has_no_cwd_slot() {
    let request = Request::decode(&base_request(0), &[0u8; EXTENSION_BYTES]);
    assert_eq!(request.flags, 0);
    assert_eq!(request.cwd, 0);
    assert_eq!(request.cwd_len, 0);
    assert_eq!(request.image, 0x1000);
    assert_eq!(request.image_len, 0x200);
    assert_eq!(request.path, 0x3000);
    assert_eq!(request.path_len, 5);
    assert_eq!(request.close_count, 2);
}

#[test]
fn the_cwd_flag_carries_the_directory_pointer_and_length() {
    let mut extension = [0u8; EXTENSION_BYTES];
    extension[0..8].copy_from_slice(&0x7000u64.to_le_bytes());
    extension[8..16].copy_from_slice(&11u64.to_le_bytes());
    let request = Request::decode(&base_request(EXEC_FLAG_CWD), &extension);
    assert_eq!(request.flags, EXEC_FLAG_CWD);
    assert_eq!(request.cwd, 0x7000);
    assert_eq!(request.cwd_len, 11);
}

#[test]
fn an_unknown_flag_is_rejected_by_the_mask() {
    let request = Request::decode(&base_request(0x2), &[0u8; EXTENSION_BYTES]);
    assert_ne!(request.flags & !EXEC_FLAG_CWD, 0);
    assert_eq!(request.cwd_len, 0, "no cwd extension is decoded");
}
