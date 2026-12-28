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
#[test]
fn sound_slider_clamps_and_mute_preserves_the_level() {
    use crossterm::event::KeyCode::*;
    assert_eq!(super::adjust([98, 0], Right), [100, 0]);
    assert_eq!(super::adjust([2, 0], Left), [0, 0]);
    assert_eq!(super::adjust([62, 0], Char('m')), [62, 1]);
    assert_eq!(super::adjust([62, 1], Char('m')), [62, 0]);
}
