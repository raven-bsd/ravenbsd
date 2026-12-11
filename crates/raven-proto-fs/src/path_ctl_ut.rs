// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the VFS path-control records.

use super::*;

fn roundtrip(value: PathCtl, expected_len: usize) {
    let mut buffer = [0u8; 64];
    let length = value.encode(&mut buffer).expect("encode");
    assert_eq!(length, expected_len, "record length for {:?}", value.op());
    assert_eq!(
        PathCtl::decode(value.op(), &buffer[..length]).expect("decode"),
        value
    );
}

#[test]
fn every_record_round_trips_at_its_exact_length() {
    roundtrip(
        PathCtl::OpenAt {
            dir: 3,
            flags: 0x401,
            mode: 0o644,
            len: 9,
            path: 0x1000,
        },
        32,
    );
    roundtrip(PathCtl::SetCwd { dir: 7 }, 16);
    roundtrip(
        PathCtl::GetCwd {
            cap: 256,
            dst: 0x2000,
        },
        24,
    );
    roundtrip(
        PathCtl::Forward {
            parent_request: 11,
            target: 12,
            operation: 4,
            flags: 0,
            len: 8,
            input: 0x3000,
            out_len: 64,
            output: 0x3100,
        },
        48,
    );
    roundtrip(
        PathCtl::RequestAnchors {
            request: 13,
            out: 0x4000,
        },
        24,
    );
    roundtrip(
        PathCtl::MountCtl {
            kind: 1,
            target: 14,
            mount: 0,
            out: 0x5000,
        },
        32,
    );
    roundtrip(
        PathCtl::BindOfd {
            active_request: 15,
            mount_ctl: 16,
            target_file: 17,
            node_type: 2,
        },
        24,
    );
}

#[test]
fn a_wrong_version_is_rejected() {
    let mut buffer = [0u8; 16];
    let length = PathCtl::SetCwd { dir: 1 }
        .encode(&mut buffer)
        .expect("encode");
    buffer[0..2].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(
        PathCtl::decode(OP_SET_CWD, &buffer[..length]),
        Err(ProtoError::UnsupportedVersion)
    );
}

#[test]
fn reserved_header_and_body_bits_are_rejected() {
    let mut buffer = [0u8; 16];
    let length = PathCtl::SetCwd { dir: 1 }
        .encode(&mut buffer)
        .expect("encode");
    buffer[2..4].copy_from_slice(&1u16.to_le_bytes());
    assert_eq!(
        PathCtl::decode(OP_SET_CWD, &buffer[..length]),
        Err(ProtoError::Malformed)
    );
    let mut buffer = [0u8; 16];
    let length = PathCtl::SetCwd { dir: 1 }
        .encode(&mut buffer)
        .expect("encode");
    buffer[12..16].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(
        PathCtl::decode(OP_SET_CWD, &buffer[..length]),
        Err(ProtoError::Malformed)
    );
}

#[test]
fn unknown_ops_truncation_and_trailing_bytes_are_rejected() {
    let mut buffer = [0u8; 17];
    let length = PathCtl::SetCwd { dir: 1 }
        .encode(&mut buffer)
        .expect("encode");
    assert_eq!(
        PathCtl::decode(99, &buffer[..length]),
        Err(ProtoError::UnknownOp(99))
    );
    assert_eq!(
        PathCtl::decode(OP_SET_CWD, &buffer[..length - 1]),
        Err(ProtoError::Truncated)
    );
    buffer[length] = 0;
    assert_eq!(
        PathCtl::decode(OP_SET_CWD, &buffer[..length + 1]),
        Err(ProtoError::TrailingBytes)
    );
}
