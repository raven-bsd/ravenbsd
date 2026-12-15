// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `vsyslog_r` formatting and mask tests over the same pure helpers the export uses.

use super::*;

const LOG_USER: c_int = 1 << 3;
const LOG_LOCAL0: c_int = 16 << 3;
const LOG_ERR: c_int = 3;
const LOG_INFO: c_int = 6;

#[test]
fn routine_syslog_is_native_only_and_perror_is_explicit() {
    for (options, expected_stderr) in [(0, false), (0x20, true)] {
        let mut native = alloc::vec::Vec::new();
        let mut stderr = alloc::vec::Vec::new();
        deliver(
            options,
            b"<14>app: hello\n",
            |bytes| native.extend_from_slice(bytes),
            |bytes| stderr.extend_from_slice(bytes),
        );
        assert_eq!(native, b"<14>app: hello\n");
        assert_eq!(!stderr.is_empty(), expected_stderr);
    }
}

fn text(out: &[u8], length: usize) -> &[u8] {
    out.get(..length).unwrap_or(&[])
}

#[test]
fn vsyslog_r_formats_priority_tag_and_message() {
    let mut out = [0u8; 768];
    let length = format_line(b"app", LOG_USER, LOG_INFO, b"hello", &mut out).expect("line");
    assert_eq!(text(&out, length), b"<14>app: hello\n");
}

#[test]
fn vsyslog_r_keeps_an_explicit_facility() {
    let mut out = [0u8; 768];
    let length =
        format_line(b"app", LOG_USER, LOG_LOCAL0 | LOG_INFO, b"hello", &mut out).expect("line");
    assert_eq!(text(&out, length), b"<134>app: hello\n");
}

#[test]
fn vsyslog_r_formats_an_empty_tag() {
    let mut out = [0u8; 768];
    let length = format_line(b"", LOG_USER, LOG_INFO, b"hello", &mut out).expect("line");
    assert_eq!(text(&out, length), b"<14>hello\n");
}

#[test]
fn vsyslog_r_applies_the_data_mask() {
    assert!(enabled_in(0xff, LOG_INFO));
    assert!(enabled_in(1 << LOG_INFO, LOG_INFO));
    assert!(!enabled_in(1 << LOG_ERR, LOG_INFO));
    assert!(!enabled_in(0, LOG_INFO));
}

#[test]
fn syslog_data_matches_the_c_header_layout() {
    use core::mem::{offset_of, size_of};
    assert_eq!(size_of::<SyslogData>(), 296);
    assert_eq!(offset_of!(SyslogData, log_version), 0);
    assert_eq!(offset_of!(SyslogData, log_file), 4);
    assert_eq!(offset_of!(SyslogData, log_connected), 8);
    assert_eq!(offset_of!(SyslogData, log_opened), 12);
    assert_eq!(offset_of!(SyslogData, log_stat), 16);
    assert_eq!(offset_of!(SyslogData, log_tag), 24);
    assert_eq!(offset_of!(SyslogData, log_hostname), 32);
    assert_eq!(offset_of!(SyslogData, log_fac), 288);
    assert_eq!(offset_of!(SyslogData, log_mask), 292);
}

#[test]
fn closelog_r_resets_the_reentrant_state() {
    let mut data = SyslogData {
        log_version: 1,
        log_file: 7,
        log_connected: 1,
        log_opened: 1,
        log_stat: 0,
        log_tag: c"tag".as_ptr(),
        log_hostname: [0; 256],
        log_fac: 1 << 3,
        log_mask: 0xff,
    };
    close_r(&mut data);
    assert_eq!(data.log_file, -1);
    assert_eq!(data.log_connected, 0);
    assert_eq!(data.log_opened, 0);
    assert!(data.log_tag.is_null());
    assert_eq!(data.log_fac, 1 << 3);
    assert_eq!(data.log_mask, 0xff);
}
