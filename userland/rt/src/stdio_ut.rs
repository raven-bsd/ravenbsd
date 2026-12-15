// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for inherited standard descriptors and output retry policy.

use super::*;

fn push_u16(bytes: &mut Vec<u8>, value: u16) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn block(version: u16, entries: &[(i32, u32, u8, u32, u32)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RFDM");
    push_u16(&mut bytes, version);
    push_u16(&mut bytes, u16::try_from(entries.len()).expect("count"));
    for (fd, handle, kind, status, event) in entries {
        bytes.extend_from_slice(&fd.to_le_bytes());
        push_u32(&mut bytes, *handle);
        bytes.push(*kind);
        bytes.push(0);
        push_u32(&mut bytes, *status);
        push_u32(&mut bytes, u32::MAX);
        if version >= 2 {
            push_u32(&mut bytes, *event);
            push_u32(&mut bytes, 0);
        }
        if version >= 3 {
            for value in [0i32, 0, 0] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            bytes.push(0);
        }
        if version >= 4 {
            bytes.push(0);
            bytes.extend_from_slice(&[0u8; 12]);
        }
        if version >= 5 {
            bytes.push(0);
        }
    }
    bytes
}

#[test]
fn version_one_stdio_entry_is_found() {
    let bytes = block(
        1,
        &[
            (0, 0x10, 0xff, 0, 0),
            (1, 0x20, 0xff, 0, 0),
            (2, 0x21, 0xff, 0, 0),
        ],
    );
    let out = find_inherited_fd(&bytes, 3, 1)
        .expect("decode")
        .expect("stdout");
    assert_eq!(out.handle, Handle(0x20));
    assert_eq!(out.event, None);
    let error = find_inherited_fd(&bytes, 3, 2)
        .expect("decode")
        .expect("stderr");
    assert_eq!(error.handle, Handle(0x21));
}
#[test]
fn version_five_pipe_and_event_fields_are_preserved() {
    let bytes = block(5, &[(1, 0x100, 4, 0, 0), (2, 0x200, 3, O_NONBLOCK, 0x300)]);
    let output = find_inherited_fd(&bytes, 2, 1)
        .expect("decode")
        .expect("stdout");
    assert_eq!(output.kind, 4);
    assert_eq!(output.status, 0);
    assert_eq!(output.event, None);
    let error = find_inherited_fd(&bytes, 2, 2)
        .expect("decode")
        .expect("stderr");
    assert_eq!(error.kind, 3);
    assert_eq!(error.status, O_NONBLOCK);
    assert_eq!(error.event, Some(Handle(0x300)));
}

#[test]
fn missing_descriptor_is_distinct_from_a_malformed_block() {
    let bytes = block(5, &[(2, 0x20, 4, 0, 0)]);
    assert_eq!(find_inherited_fd(&bytes, 1, 1), Ok(None));
    assert_eq!(find_inherited_fd(&bytes, 2, 1), Err(Errno::EPROTO));
    assert_eq!(
        find_inherited_fd(&bytes[..bytes.len() - 1], 1, 2),
        Err(Errno::EPROTO)
    );
    let mut bad = bytes;
    bad[0] = b'X';
    assert_eq!(find_inherited_fd(&bad, 1, 2), Err(Errno::EPROTO));
}

#[test]
fn unknown_version_is_rejected() {
    let bytes = block(6, &[(1, 0x20, 4, 0, 0)]);
    assert_eq!(find_inherited_fd(&bytes, 1, 1), Err(Errno::EPROTO));
}

#[test]
fn partial_writes_are_retried_until_all_bytes_arrive() {
    let entry = InheritedFd::new(1, Handle(7), KIND_PIPE, 0, None);
    let mut seen = Vec::new();
    let mut chunks = Vec::new();
    let mut wait_calls = 0;
    write_all_with(
        entry,
        b"abcdef",
        &mut |handle, bytes| {
            assert_eq!(handle, Handle(7));
            chunks.push(bytes.len());
            seen.push(bytes[0]);
            Ok(1)
        },
        &mut |_| {
            wait_calls += 1;
            Ok(())
        },
    )
    .expect("write");
    assert_eq!(seen, b"abcdef");
    assert_eq!(chunks, vec![6, 5, 4, 3, 2, 1]);
    assert_eq!(wait_calls, 0);
}

#[test]
fn blocking_pipe_waits_on_eagain_then_completes() {
    let entry = InheritedFd::new(1, Handle(9), KIND_PIPE, 0, None);
    let mut attempts = 0;
    let mut waits = 0;
    let mut output = Vec::new();
    write_all_with(
        entry,
        b"hello",
        &mut |_, bytes| {
            attempts += 1;
            if attempts == 1 {
                Err(Errno::EAGAIN)
            } else {
                output.extend_from_slice(bytes);
                Ok(bytes.len())
            }
        },
        &mut |seen| {
            assert_eq!(seen, entry);
            waits += 1;
            Ok(())
        },
    )
    .expect("write");
    assert_eq!(attempts, 2);
    assert_eq!(waits, 1);
    assert_eq!(output, b"hello");
}

#[test]
fn nonblocking_pipe_reports_eagain_without_waiting() {
    let entry = InheritedFd::new(1, Handle(9), KIND_PIPE, O_NONBLOCK, None);
    let mut waits = 0;
    let result = write_all_with(entry, b"hello", &mut |_, _| Err(Errno::EAGAIN), &mut |_| {
        waits += 1;
        Ok(())
    });
    assert_eq!(result, Err(Errno::EAGAIN));
    assert_eq!(waits, 0);
}

#[test]
fn zero_length_and_oversized_writes_fail_closed() {
    let entry = InheritedFd::new(1, Handle(9), 4, 0, None);
    assert_eq!(
        write_all_with(entry, b"x", &mut |_, _| Ok(0), &mut |_| Ok(())),
        Err(Errno::EIO)
    );
    assert_eq!(
        write_all_with(entry, b"x", &mut |_, _| Ok(2), &mut |_| Ok(())),
        Err(Errno::EIO)
    );
}

#[test]
fn hard_write_error_stops_retrying() {
    let entry = InheritedFd::new(1, Handle(9), 4, 0, None);
    let mut calls = 0;
    let result = write_all_with(
        entry,
        b"data",
        &mut |_, _| {
            calls += 1;
            Err(Errno::EPIPE)
        },
        &mut |_| Ok(()),
    );
    assert_eq!(result, Err(Errno::EPIPE));
    assert_eq!(calls, 1);
}
