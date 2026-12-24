// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::io;

use super::terminal_hangup;

#[test]
fn terminal_hangup_recognizes_eof_and_broken_pipe() {
    for kind in [io::ErrorKind::UnexpectedEof, io::ErrorKind::BrokenPipe] {
        assert!(terminal_hangup(&io::Error::new(kind, "PTY closed")));
    }
    assert!(!terminal_hangup(&io::Error::new(
        io::ErrorKind::WouldBlock,
        "still open"
    )));
}
