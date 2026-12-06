// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the unbounded `sprintf` sink.

use super::*;

#[test]
fn writes_conversions_at_successive_offsets() {
    let mut buf = [0xAAu8; 16];
    let mut sink = UnboundedSink::new(buf.as_mut_ptr());

    assert!(sink.write(b"42").is_ok());
    assert!(sink.pad(b' ', 2).is_ok());
    assert!(sink.write(b"ok").is_ok());

    assert_eq!(sink.len(), 6);
    assert_eq!(&buf[..6], b"42  ok");
    assert_eq!(buf[6], 0xAA);
}

#[test]
fn an_empty_write_changes_nothing() {
    let mut buf = [0xAAu8; 4];
    let mut sink = UnboundedSink::new(buf.as_mut_ptr());

    assert!(sink.write(b"").is_ok());
    assert!(sink.pad(b'x', 0).is_ok());

    assert_eq!(sink.len(), 0);
    assert_eq!(buf, [0xAAu8; 4]);
}
