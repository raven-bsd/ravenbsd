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
fn a_partial_file_page_keeps_only_its_file_bytes_and_the_tail_is_zeroed() {
    // Four file pages with a 0x100-byte partial last page, then two anonymous BSS pages.
    let pieces = file_pieces(6 * PAGE, (4 * PAGE - 0x100) as u64).expect("pieces");
    assert_eq!(pieces.file_len, 4 * PAGE);
    assert_eq!(pieces.tail, 0x100);
    assert_eq!(pieces.bss, 2 * PAGE);
}

#[test]
fn an_aligned_file_end_has_no_page_tail() {
    let pieces = file_pieces(4 * PAGE, (4 * PAGE) as u64).expect("pieces");
    assert_eq!(pieces.file_len, 4 * PAGE);
    assert_eq!(pieces.tail, 0);
    assert_eq!(pieces.bss, 0);
}

#[test]
fn an_empty_file_is_all_anonymous_bss() {
    let pieces = file_pieces(2 * PAGE, 0).expect("pieces");
    assert_eq!(pieces.file_len, 0);
    assert_eq!(pieces.tail, 0);
    assert_eq!(pieces.bss, 2 * PAGE);
}

#[test]
fn more_file_bytes_than_the_mapping_is_invalid() {
    assert_eq!(file_pieces(PAGE, (PAGE + 1) as u64), Err(MapErrKind::Inval));
}

#[test]
fn an_unaligned_mapping_length_is_invalid() {
    assert_eq!(file_pieces(PAGE - 1, 0), Err(MapErrKind::Inval));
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
