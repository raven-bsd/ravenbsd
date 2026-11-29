// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn getwd_copies_the_path_and_terminates_it() {
    let mut buf = [0xffu8; 16];
    assert_eq!(getwd_into(&mut buf, Some(b"/tmp"), b"ignored"), Some(4));
    assert_eq!(&buf[..5], b"/tmp\0");
    assert_eq!(buf[5], 0xff);
}

#[test]
fn getwd_reports_a_too_long_path_as_failure() {
    let mut buf = [0u8; 8];
    assert_eq!(
        getwd_into(&mut buf, Some(b"/a/very/long/path"), b"long"),
        None
    );
    assert_eq!(&buf[..5], b"long\0");
}

#[test]
fn getwd_writes_the_error_text_and_returns_null() {
    let mut buf = [0u8; 16];
    assert_eq!(getwd_into(&mut buf, None, b"ENOENT"), None);
    assert_eq!(&buf[..7], b"ENOENT\0");
}
