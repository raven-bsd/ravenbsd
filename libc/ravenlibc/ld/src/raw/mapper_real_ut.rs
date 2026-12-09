// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn the_mmap_request_has_the_file_protocol_shape() {
    let request = encode_mmap_request(0x1_0000_2000, 0x3000).expect("request");
    assert_eq!(request.len(), MMAP_REQUEST_LEN);
    assert_eq!(
        u16::from_le_bytes(request[0..2].try_into().expect("version")),
        1
    );
    assert_eq!(
        u16::from_le_bytes(request[2..4].try_into().expect("op")),
        23
    );
    assert_eq!(
        u32::from_le_bytes(request[4..8].try_into().expect("flags")),
        0
    );
    assert_eq!(
        u32::from_le_bytes(request[8..12].try_into().expect("offset low")),
        0x2000
    );
    assert_eq!(
        u32::from_le_bytes(request[12..16].try_into().expect("offset high")),
        1
    );
    assert_eq!(
        u64::from_le_bytes(request[16..24].try_into().expect("length")),
        0x3000
    );
    assert_eq!(
        u32::from_le_bytes(request[24..28].try_into().expect("mmap flags")),
        0
    );
}

#[test]
fn a_page_aligned_request_encodes_the_offset_in_one_word() {
    let request = encode_mmap_request(0x4000, PAGE).expect("request");
    assert_eq!(
        u32::from_le_bytes(request[8..12].try_into().expect("offset low")),
        0x4000
    );
    assert_eq!(
        u32::from_le_bytes(request[12..16].try_into().expect("offset high")),
        0
    );
    assert_eq!(
        u64::from_le_bytes(request[16..24].try_into().expect("length")),
        0x1000
    );
}
