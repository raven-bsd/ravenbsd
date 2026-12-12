// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the provider-facing FsNode records.

use super::*;

fn roundtrip(value: FsNode<'_>, expected_len: usize) {
    let mut buffer = [0u8; 4096];
    let length = value.encode(&mut buffer).expect("encode");
    assert_eq!(
        length,
        expected_len,
        "record length for kind {}",
        value.kind()
    );
    assert_eq!(FsNode::decode(&buffer[..length]).expect("decode"), value);
}

#[test]
fn every_node_record_round_trips_at_its_exact_length() {
    roundtrip(FsNode::Root { flags: 1 }, 20);
    roundtrip(
        FsNode::Child {
            dir_ref: 3,
            need_link: true,
            name: b"name",
        },
        34,
    );
    roundtrip(FsNode::Parent { dir_ref: 4 }, 24);
    roundtrip(
        FsNode::OpenFinal {
            parent: 5,
            expected: EXPECT_MISSING,
            wire_flags: 0x41,
            mode: 0o644,
            requires_dir: false,
            name: b"leaf",
        },
        50,
    );
    roundtrip(
        FsNode::PathFinal {
            parent: 6,
            expected: 7,
            second: EXPECT_MISSING,
            second_parent: 0,
            root: 0,
            name: b"leaf",
            second_name: b"",
            request: b"call",
        },
        68,
    );
    roundtrip(
        FsNode::PathFinal {
            parent: 6,
            expected: 7,
            second: EXPECT_MISSING,
            second_parent: 9,
            root: 0,
            name: b"leaf",
            second_name: b"dst",
            request: b"call",
        },
        73,
    );
    roundtrip(
        FsNode::DirRead {
            dir_ref: 8,
            cookie: 9,
            cap: 512,
        },
        40,
    );
}

#[test]
fn a_wrong_version_or_reserved_bit_is_rejected() {
    let mut buffer = [0u8; 64];
    let length = FsNode::Root { flags: 0 }
        .encode(&mut buffer)
        .expect("encode");
    buffer[0..2].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(
        FsNode::decode(&buffer[..length]),
        Err(ProtoError::UnsupportedVersion)
    );
    let mut buffer = [0u8; 64];
    let length = FsNode::Root { flags: 0 }
        .encode(&mut buffer)
        .expect("encode");
    buffer[14..16].copy_from_slice(&1u16.to_le_bytes());
    assert_eq!(
        FsNode::decode(&buffer[..length]),
        Err(ProtoError::Malformed)
    );
}

#[test]
fn unknown_kinds_and_bad_input_counts_are_rejected() {
    let mut buffer = [0u8; 64];
    let length = FsNode::Root { flags: 0 }
        .encode(&mut buffer)
        .expect("encode");
    buffer[8..10].copy_from_slice(&99u16.to_le_bytes());
    assert_eq!(
        FsNode::decode(&buffer[..length]),
        Err(ProtoError::UnknownOp(99))
    );
    let mut buffer = [0u8; 64];
    let length = FsNode::Root { flags: 0 }
        .encode(&mut buffer)
        .expect("encode");
    buffer[12..16].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(
        FsNode::decode(&buffer[..length]),
        Err(ProtoError::Malformed)
    );
}

#[test]
fn names_are_bounded_to_one_valid_component() {
    let mut buffer = [0u8; 64];
    let child = FsNode::Child {
        dir_ref: 1,
        need_link: false,
        name: b"a/b",
    };
    assert_eq!(child.encode(&mut buffer), Err(ProtoError::InvalidName));
    let empty = FsNode::Child {
        dir_ref: 1,
        need_link: false,
        name: b"",
    };
    assert_eq!(empty.encode(&mut buffer), Err(ProtoError::InvalidName));
    assert!(valid_component(b"a"));
    assert!(valid_component(&[b'a'; MAX_NAME]));
    assert!(!valid_component(&[b'a'; MAX_NAME + 1]));
}

#[test]
fn the_reply_round_trips_and_rejects_bad_framing() {
    let reply = FsNodeReply {
        kind: 4,
        flags: 1,
        reference: 42,
        cookie: 9,
        length: 17,
    };
    let mut buffer = [0u8; 64];
    let length = reply.encode(&mut buffer).expect("encode");
    assert_eq!(length, 36);
    assert_eq!(FsNodeReply::decode(&buffer[..length]), Ok(reply));
    buffer[0..2].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(
        FsNodeReply::decode(&buffer[..length]),
        Err(ProtoError::UnsupportedVersion)
    );
    buffer[0..2].copy_from_slice(&1u16.to_le_bytes());
    assert_eq!(
        FsNodeReply::decode(&buffer[..length - 1]),
        Err(ProtoError::Truncated)
    );
}
