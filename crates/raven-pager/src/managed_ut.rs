// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the managed pager operation packet.

use super::*;

fn key() -> FileKey {
    FileKey::new(ProviderId::new(7).expect("provider"), 42, 5).expect("key")
}

fn lease() -> LeaseToken {
    LeaseToken::new(9).expect("lease")
}

#[test]
fn page_operations_round_trip() {
    for packet in [
        ManagedPacket::page_in(key(), 3, 11, 2, lease()),
        ManagedPacket::page_out(key(), 3, 11, 2, lease()),
        ManagedPacket::release(key(), 3, lease()),
        ManagedPacket::flush(key(), 3, 11, lease(), 0, 8192),
    ] {
        let mut bytes = [0u8; MANAGED_FLUSH_SIZE];
        let length = packet.encode(&mut bytes).expect("encode");
        assert_eq!(ManagedPacket::decode(&bytes[..length]), Ok(packet));
    }
}

#[test]
fn release_has_zero_page_and_sequence() {
    let packet = ManagedPacket::release(key(), 3, lease());
    let mut bytes = [0u8; MANAGED_SIZE];
    let length = packet.encode(&mut bytes).expect("encode");
    let decoded = ManagedPacket::decode(&bytes[..length]).expect("decode");
    assert_eq!(decoded.page, 0);
    assert_eq!(decoded.seq, 0);
    assert_eq!(decoded.op, FILE_RELEASE);
}

#[test]
fn identity_and_range_are_validated() {
    let packet = ManagedPacket::page_in(key(), 3, 11, 2, lease());
    let mut bytes = [0u8; MANAGED_SIZE];
    packet.encode(&mut bytes).expect("encode");

    let mut bad = bytes;
    bad[0] ^= 0xff;
    assert_eq!(ManagedPacket::decode(&bad), Err(ManagedError::BadMagic));

    let mut bad = bytes;
    bad[4] = 12;
    assert_eq!(ManagedPacket::decode(&bad), Err(ManagedError::BadOp));

    let mut bad = bytes;
    bad[6] = 1;
    assert_eq!(ManagedPacket::decode(&bad), Err(ManagedError::BadReserved));

    let mut bad = bytes;
    bad[MANAGED_HEADER] = 0;
    bad[MANAGED_HEADER + 1] = 0;
    bad[MANAGED_HEADER + 2] = 0;
    bad[MANAGED_HEADER + 3] = 0;
    bad[MANAGED_HEADER + 4] = 0;
    bad[MANAGED_HEADER + 5] = 0;
    bad[MANAGED_HEADER + 6] = 0;
    bad[MANAGED_HEADER + 7] = 0;
    assert_eq!(ManagedPacket::decode(&bad), Err(ManagedError::BadIdentity));

    let bad_range = ManagedPacket::flush(key(), 3, 11, lease(), 8192, 4096);
    let mut bad = [0u8; MANAGED_FLUSH_SIZE];
    assert_eq!(bad_range.encode(&mut bad), Err(ManagedError::BadRange));
}

#[test]
fn short_packet_is_rejected() {
    assert_eq!(
        ManagedPacket::decode(&[0u8; MANAGED_SIZE - 1]),
        Err(ManagedError::TooShort)
    );
    let packet = ManagedPacket::flush(key(), 3, 11, lease(), 0, 8192);
    let mut short = [0u8; MANAGED_SIZE];
    assert_eq!(packet.encode(&mut short), Err(ManagedError::TooShort));
}
