// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the raw `fb:console` pass-through.

use super::*;

#[test]
fn ansi_sgr_and_utf8_bytes_are_forwarded_unchanged() {
    let bytes = b"\x1b[?2026h\x1b[?1049h\x1b[38;5;183mhello \x1b[0m\r\x1b[J\x1b[2;3H\xce\xbb\x1b[?25l\x1b[?2026l";
    let mut seen = Vec::new();
    forward(bytes, |chunk| -> Result<(), ()> {
        seen.extend_from_slice(chunk);
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, bytes);
}

#[test]
fn large_streams_split_only_at_the_debug_write_limit_in_order() {
    let mut bytes = Vec::with_capacity(DEBUG_WRITE_CHUNK * 2 + 7);
    for index in 0..bytes.capacity() {
        bytes.push(b"abc"[index % 3]);
    }
    let mut chunks = Vec::new();
    forward(&bytes, |chunk| -> Result<(), ()> {
        chunks.push(chunk.to_vec());
        Ok(())
    })
    .unwrap();
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].len(), DEBUG_WRITE_CHUNK);
    assert_eq!(chunks[1].len(), DEBUG_WRITE_CHUNK);
    assert_eq!(chunks[2].len(), 7);
    assert_eq!(chunks.concat(), bytes);
}

#[test]
fn split_escape_sequences_survive_the_chunk_boundary() {
    let mut bytes = vec![b'x'; DEBUG_WRITE_CHUNK - 2];
    bytes.extend_from_slice(b"\x1b[38;5;183mR\x1b[0m\x1b[?25l");
    let mut seen = Vec::new();
    forward(&bytes, |chunk| -> Result<(), ()> {
        seen.extend_from_slice(chunk);
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, bytes);
}

#[test]
fn a_write_error_stops_forwarding() {
    let bytes = vec![b'a'; DEBUG_WRITE_CHUNK + 1];
    let mut calls = 0usize;
    let result = forward(&bytes, |_| -> Result<(), usize> {
        calls += 1;
        Err(calls)
    });
    assert_eq!(result, Err(1));
    assert_eq!(calls, 1);
}
