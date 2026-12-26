// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

/// Fail the test when a fixture line does not parse.
fn parsed(line: &[u8]) -> raven_libc_pwd::Passwd {
    let entry = entry_from_line(line);
    assert!(entry.is_some(), "fixture line did not parse");
    match entry {
        Some(entry) => entry,
        None => raven_libc_pwd::Passwd {
            name: String::new(),
            passwd: String::new(),
            uid: 0,
            gid: 0,
            gecos: String::new(),
            dir: String::new(),
            shell: String::new(),
        },
    }
}

#[test]
fn parse_keeps_every_field_and_drops_the_newline() {
    let entry = parsed(b"root:x:0:0:root:/root:/usr/bin/sh\n");
    assert_eq!(entry.name, "root");
    assert_eq!(entry.passwd, "x");
    assert_eq!(entry.uid, 0);
    assert_eq!(entry.gid, 0);
    assert_eq!(entry.gecos, "root");
    assert_eq!(entry.dir, "/root");
    assert_eq!(entry.shell, "/usr/bin/sh");
}

#[test]
fn parse_accepts_a_crlf_line() {
    let entry = parsed(b"alice:x:1000:1000:Alice:/home/alice:/usr/bin/rsh\r\n");
    assert_eq!(entry.name, "alice");
    assert_eq!(entry.shell, "/usr/bin/rsh");
}

#[test]
fn parse_rejects_a_line_without_seven_fields() {
    assert!(entry_from_line(b"root:x:0:0:root:/root\n").is_none());
}

#[test]
fn a_null_stream_fails_with_ebadf() {
    // SAFETY: a null stream is the exact invalid input this call must reject.
    let entry = unsafe { fgetpwent(core::ptr::null_mut()) };
    assert!(entry.is_null());
    assert_eq!(crate::ffi::errno::get(), raven_libc_abi::errno::EBADF);
}
