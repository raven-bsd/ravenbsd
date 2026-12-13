// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{
    Begin, End, Frame, LINE_BYTES, Mode, ParseError, Reason, checksum, encode, encode_console,
    parse,
};
use crate::capture::CaptureRecord;

const HEADER: &[u8] = b"DTR1 BEGIN 7 pid 42 1 5 15 a9c4475b\n";
const FOOTER: &[u8] = b"DTR1 END 7 15 9 2 3 1 1 4 2 budget 9f141257\n";

fn header() -> Frame {
    Frame::Begin(Begin {
        generation: 7,
        mode: Mode::Pid,
        target: 42,
        flags: 1,
        start_ns: 5,
        deadline_ns: 15,
    })
}

fn footer() -> Frame {
    Frame::End(End {
        generation: 7,
        cut_ns: 15,
        attempts: 9,
        emitted: 2,
        full: 3,
        unsupported: 1,
        copy: 1,
        coverage: 4,
        discard: 2,
        reason: Reason::Budget,
    })
}

#[test]
fn frame_exchange_has_independent_golden_bytes() {
    assert_eq!(checksum(b"123456789"), 0xcbf4_3926);
    for (wire, value) in [(HEADER, header()), (FOOTER, footer())] {
        assert_eq!(parse(wire), Ok(Some(value)));
        assert_eq!(encode(value).unwrap().as_bytes(), wire);
    }
    let crlf = b"DTR1 BEGIN 7 pid 42 1 5 15 a9c4475b\r\n";
    assert_eq!(parse(crlf), Ok(Some(header())));
}

#[test]
fn console_separator_preserves_golden_frames_crc_and_fixed_write_bound() {
    for (wire, value) in [(HEADER, header()), (FOOTER, footer())] {
        let console = encode_console(value).unwrap();
        assert_eq!(console.as_bytes()[0], b'\n');
        assert_eq!(&console.as_bytes()[1..], wire);
        assert!(console.as_bytes().len() <= LINE_BYTES);
        assert_eq!(parse(&console.as_bytes()[1..]), Ok(Some(value)));
    }
}

#[test]
fn event_round_trips_and_a_missing_or_changed_byte_is_not_clean() {
    let event = Frame::Event(
        7,
        CaptureRecord {
            seq: 1,
            ns: 9,
            root: 3,
            id: 3,
            pid: 42,
            tid: 8,
            kind: 1,
            ..CaptureRecord::default()
        },
    );
    let line = encode(event).unwrap();
    assert_eq!(line.as_bytes().len(), b"DTR1 EV 7 ".len() + 176 + 10);
    assert_eq!(parse(line.as_bytes()), Ok(Some(event)));
    let mut bad = line.as_bytes().to_vec();
    bad[12] = b'9';
    assert_eq!(parse(&bad), Err(ParseError::Checksum));
    assert_eq!(parse(&bad[..bad.len() - 1]), Err(ParseError::Line));
    assert_eq!(parse(b"svcd: getty up\n"), Ok(None));
    assert_eq!(parse(b"DTR2 BEGIN 1\n"), Err(ParseError::Version));
    let mut long = vec![b'x'; LINE_BYTES + 1];
    long[..5].copy_from_slice(b"DTR1 ");
    assert_eq!(parse(&long), Err(ParseError::Line));
}

#[test]
fn valid_crc_is_not_a_substitute_for_valid_fields() {
    let checked = |body: &str| format!("{body} {:08x}\n", checksum(body.as_bytes()));
    for invalid in [
        "DTR1 BEGIN 7  pid 42 1 5 15",
        "DTR1 BEGIN 7 pid 0 1 5 15",
        "DTR1 BEGIN 7 service 1 1 5 15",
        "DTR1 END 7 15 10 2 3 1 1 4 2 budget",
        "DTR1 END 7 15 9 2 3 1 1 4 2 deadline",
        "DTR1 END 7 15 9 2 18446744073709551615 1 1 4 2 budget",
    ] {
        assert_eq!(
            parse(checked(invalid).as_bytes()),
            Err(ParseError::Fields),
            "{invalid}"
        );
    }
}
