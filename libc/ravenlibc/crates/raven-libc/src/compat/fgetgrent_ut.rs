// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

/// Fail the test when a fixture line does not parse.
fn parsed(line: &[u8]) -> raven_libc_pwd::Group {
    let entry = entry_from_line(line);
    assert!(entry.is_some(), "fixture line did not parse");
    match entry {
        Some(entry) => entry,
        None => raven_libc_pwd::Group {
            name: String::new(),
            passwd: String::new(),
            gid: 0,
            mem: Vec::new(),
        },
    }
}

#[test]
fn parse_keeps_the_member_list_and_drops_the_newline() {
    let entry = parsed(b"wheel:x:0:root,alice\n");
    assert_eq!(entry.name, "wheel");
    assert_eq!(entry.passwd, "x");
    assert_eq!(entry.gid, 0);
    assert_eq!(entry.mem, vec!["root".to_string(), "alice".to_string()]);
}

#[test]
fn parse_accepts_a_crlf_line_without_members() {
    let entry = parsed(b"daemon:x:1:\r\n");
    assert_eq!(entry.name, "daemon");
    assert!(entry.mem.is_empty());
}

#[test]
fn parse_rejects_a_line_without_four_fields() {
    assert!(entry_from_line(b"wheel:x:0\n").is_none());
}

#[test]
fn a_null_stream_fails_with_ebadf() {
    // SAFETY: a null stream is the exact invalid input this call must reject.
    let entry = unsafe { fgetgrent(core::ptr::null_mut()) };
    assert!(entry.is_null());
    assert_eq!(crate::ffi::errno::get(), raven_libc_abi::errno::EBADF);
}
