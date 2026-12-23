// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for inherited standard descriptors and output retry policy.

use super::*;

#[test]
fn session_authentication_does_not_open_a_console_or_fixed_pty() {
    for source in [
        include_str!("../../bin/su/src/main.rs"),
        include_str!("../../bin/passwd/src/main.rs"),
        include_str!("../../../crates/raven-userdb/src/rt.rs"),
    ] {
        assert!(
            !source.contains("Console::open"),
            "authentication opens console"
        );
        assert!(!source.contains("\"tty:console\""), "input opens console");
        assert!(!source.contains("\"pty:slave\""), "input opens pair zero");
    }
}

#[test]
fn ordinary_filters_read_stdin_not_the_global_console() {
    for source in [
        include_str!("../../bin/ed/src/main.rs"),
        include_str!("../../bin/bc/src/main.rs"),
        include_str!("../../bin/m4/src/main.rs"),
        include_str!("../../bin/patch/src/main.rs"),
        include_str!("../../bin/xargs/src/main.rs"),
        include_str!("../../bin/uux/src/main.rs"),
        include_str!("../../bin/grep/src/main.rs"),
    ] {
        assert!(!source.contains("\"tty:console\""));
        assert!(source.contains("stdio::read_stdin"));
    }
}

#[test]
fn session_tools_do_not_default_to_the_physical_console() {
    for source in [
        include_str!("../../bin/talk/src/main.rs"),
        include_str!("../../bin/mesg/src/main.rs"),
    ] {
        assert!(!source.contains("\"tty:console\""));
        assert!(source.contains("stdio::inherited_fd"));
    }
    // rsh also runs as a standalone boot console owner. It must distinguish that role from
    // closed/malformed session descriptors, not select console merely for interactive mode.
    let rsh = include_str!("../../bin/rsh/src/main.rs");
    assert!(rsh.contains("stdio::inherited_binding(fd)"));
    assert!(rsh.contains("FdBinding::Missing => Err("));
    assert!(rsh.contains("FdBinding::NoTable => Ok(Stream::Console)"));
    assert!(!rsh.contains("let needs_tty = interactive"));
}

#[test]
fn inherited_stdin_retries_only_blocking_eagain_and_preserves_eof_and_interrupts() {
    let mut entry = InheritedFd::new(0, Handle(99), KIND_PIPE, 0, None);
    let mut attempts = 0;
    let mut waits = 0;
    let mut buffer = [0; 8];
    let count = read_with(
        entry,
        &mut buffer,
        &mut |handle, out| {
            assert_eq!(handle, Handle(99));
            attempts += 1;
            if attempts == 1 {
                return Err(Errno::EAGAIN);
            }
            out[..3].copy_from_slice(b"abc");
            Ok(3)
        },
        &mut |_| {
            waits += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(&buffer[..count], b"abc");
    assert_eq!(waits, 1);
    for result in [Ok(0), Err(Errno::EINTR), Err(Errno::EIO)] {
        assert_eq!(
            read_with(entry, &mut buffer, &mut |_, _| result, &mut |_| panic!(
                "unexpected wait"
            )),
            result
        );
    }
    entry.status = O_NONBLOCK;
    assert_eq!(
        read_with(
            entry,
            &mut buffer,
            &mut |_, _| Err(Errno::EAGAIN),
            &mut |_| panic!("nonblocking wait")
        ),
        Err(Errno::EAGAIN)
    );
    assert_eq!(
        read_with(entry, &mut buffer, &mut |_, _| Ok(9), &mut |_| Ok(())),
        Err(Errno::EIO)
    );
}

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
fn interrupted_stdout_write_resumes_at_the_unwritten_suffix() {
    let entry = InheritedFd::new(1, Handle(7), KIND_TTY, 0, None);
    let mut results = [Ok(2), Err(Errno::EINTR), Ok(3)].into_iter();
    let mut seen = Vec::new();
    let result = write_all_with(
        entry,
        b"date\n",
        &mut |_, bytes| {
            seen.push(bytes.to_vec());
            results.next().unwrap()
        },
        &mut |_| panic!("unexpected wait"),
    );
    assert_eq!(result, Ok(()));
    assert_eq!(seen, [b"date\n".as_slice(), b"te\n", b"te\n"]);
}

#[test]
fn interrupted_stdout_wait_rechecks_writability_without_replaying_bytes() {
    let entry = InheritedFd::new(1, Handle(7), KIND_PIPE, 0, None);
    let mut results = [Ok(2), Err(Errno::EAGAIN), Ok(3)].into_iter();
    let mut waits = 0;
    let mut output = Vec::new();
    let result = write_all_with(
        entry,
        b"date\n",
        &mut |_, bytes| {
            let n = results.next().unwrap()?;
            output.extend_from_slice(&bytes[..n]);
            Ok(n)
        },
        &mut |_| {
            waits += 1;
            assert_eq!(waits, 1);
            Err(Errno::EINTR)
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(waits, 1);
    assert_eq!(output, b"date\n");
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
