// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::report;
use std::io::Cursor;

#[test]
fn an_empty_console_is_not_a_clean_capture() {
    let mut output = Vec::new();
    assert_eq!(
        report(Cursor::new(b"svcd: getty up\n"), &mut output, None).unwrap(),
        1
    );
    assert_eq!(output, b"no DTrace capture\n");
}

#[test]
fn truncated_and_oversized_trace_lines_are_incomplete() {
    let mut text = b"DTR1 ".to_vec();
    text.resize(1_000_000, b'x');
    text.extend_from_slice(b"\nDTR1 BEGIN 7 pid 42 1 5 15 a9c4475b");
    let mut output = Vec::new();
    assert_eq!(report(Cursor::new(text), &mut output, None).unwrap(), 3);
    assert!(
        String::from_utf8(output)
            .unwrap()
            .contains("health=incomplete")
    );
}

#[test]
fn serial_report_is_streamed_and_a_missing_footer_is_never_clean() {
    let mut output = Vec::new();
    assert_eq!(
        report(
            Cursor::new(b"DTR1 BEGIN 7 pid 42 1 5 15 a9c4475b\n"),
            &mut output,
            None
        )
        .unwrap(),
        3
    );
    assert!(
        String::from_utf8(output)
            .unwrap()
            .contains("missing footer")
    );
}

#[test]
fn output_io_errors_are_not_reported_as_success() {
    struct Broken;
    impl std::io::Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("closed"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    assert!(report(Cursor::new(b""), Broken, None).is_err());
}
