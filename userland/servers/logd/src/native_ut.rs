// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use alloc::vec::Vec;

fn record(ns: u64, body: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&ns.to_le_bytes());
    bytes.extend_from_slice(&[2, 0]);
    bytes.extend_from_slice(&(body.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&[0; 4]);
    bytes.extend_from_slice(body);
    bytes
}

#[test]
fn early_kernel_and_late_service_records_remain_readable_without_console_echo() {
    let mut data = record(0, b"frames: free=123");
    data.extend(record(5_123_000_000, b"netd: ready\n"));
    let mut ring = Ring::new();
    ingest(&mut ring, &data).unwrap();
    let mut out = [0u8; 100];
    let (len, _) = ring.read(0, &mut out);
    assert_eq!(&out[..len], b"0.000 frames: free=123\n5.123 netd: ready\n");
}

#[test]
fn truncated_and_oversized_records_are_rejected() {
    let data = record(1, b"abc");
    for len in 1..data.len() {
        assert_eq!(ingest(&mut Ring::new(), &data[..len]), Err(Errno::EPROTO));
    }
    assert_eq!(
        ingest(&mut Ring::new(), &record(0, &[b'x'; MAX_BODY + 1])),
        Err(Errno::EPROTO)
    );
}
