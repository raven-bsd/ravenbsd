// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for terminal input mode tracking.

use super::*;

#[test]
fn modes_start_in_normal_state() {
    let parser = TerminalModeParser::new();
    assert_eq!(parser.modes(), TerminalModes::NORMAL);
    assert!(!parser.modes().application_cursor);
    assert!(!parser.modes().application_keypad);
}

#[test]
fn dec_private_mode_one_controls_application_cursor() {
    let mut parser = TerminalModeParser::new();
    assert!(parser.feed(b"\x1b[?1h"));
    assert!(parser.modes().application_cursor);
    assert!(!parser.feed(b"\x1b[?1h"));
    assert!(parser.feed(b"\x1b[?1l"));
    assert!(!parser.modes().application_cursor);
}

#[test]
fn mode_one_can_share_a_private_parameter_list() {
    let mut parser = TerminalModeParser::new();
    assert!(parser.feed(b"\x1b[?1;25h"));
    assert!(parser.modes().application_cursor);
    assert!(parser.feed(b"\x1b[?25;1l"));
    assert!(!parser.modes().application_cursor);
    for sequence in [
        &b"\x1b[?25h"[..],
        &b"\x1b[?1049h"[..],
        &b"\x1b[?10h"[..],
        &b"\x1b[?2026l"[..],
    ] {
        assert!(!parser.feed(sequence), "sequence should not match mode 1");
        assert!(!parser.modes().application_cursor);
    }
}

#[test]
fn keypad_application_mode_follows_escape_equals_and_gt() {
    let mut parser = TerminalModeParser::new();
    assert!(parser.feed(b"\x1b="));
    assert!(parser.modes().application_keypad);
    assert!(!parser.feed(b"\x1b="));
    assert!(parser.feed(b"\x1b>"));
    assert!(!parser.modes().application_keypad);
}

#[test]
fn sequences_split_across_writes_keep_parser_state() {
    for bytes in [&b"\x1b[?1h"[..], &b"\x1b="[..]] {
        let mut parser = TerminalModeParser::new();
        for &byte in bytes {
            let _ = parser.feed(&[byte]);
        }
        assert_ne!(parser.modes(), TerminalModes::NORMAL, "bytes {bytes:?}");
    }
    let mut parser = TerminalModeParser::new();
    assert!(!parser.feed(b"\x1b[?"));
    assert!(!parser.feed(b"1"));
    assert!(parser.feed(b"h"));
    assert!(parser.modes().application_cursor);
}

#[test]
fn reset_clears_both_application_modes() {
    let mut parser = TerminalModeParser::new();
    assert!(parser.feed(b"\x1b[?1h\x1b="));
    assert_eq!(
        parser.modes(),
        TerminalModes {
            application_cursor: true,
            application_keypad: true,
        }
    );
    assert!(parser.feed(b"\x1bc"));
    assert_eq!(parser.modes(), TerminalModes::NORMAL);
}

#[test]
fn osc_strings_and_charset_designations_do_not_toggle_modes() {
    let mut parser = TerminalModeParser::new();
    assert!(!parser.feed(b"\x1b]0;title ?1h = \x07"));
    assert!(!parser.feed(b"\x1bPdata ?1h\x1b\\"));
    assert!(!parser.feed(b"\x1b(B"));
    assert!(!parser.feed(b"\x1b[1;5A"));
    assert!(!parser.feed(b"plain ?1h text"));
    assert!(!parser.feed(b"\xd8\x9b[?1h"));
    assert_eq!(parser.modes(), TerminalModes::NORMAL);
}

#[test]
fn malformed_or_intermediate_csi_does_not_toggle_mode_one() {
    let mut parser = TerminalModeParser::new();
    assert!(!parser.feed(b"\x1b[?1$h"));
    assert!(!parser.feed(b"\x1b[>1h"));
    assert!(!parser.feed(b"\x1b[?1:2h"));
    assert_eq!(parser.modes(), TerminalModes::NORMAL);
}

#[test]
fn wire_encoding_round_trips_and_rejects_unknown_bits() {
    let modes = TerminalModes {
        application_cursor: true,
        application_keypad: true,
    };
    assert_eq!(modes.encode(), 3);
    assert_eq!(TerminalModes::decode(modes.encode()), modes);
    assert_eq!(TerminalModes::from_wire(0), Some(TerminalModes::NORMAL));
    assert_eq!(
        TerminalModes::from_wire(1),
        Some(TerminalModes {
            application_cursor: true,
            application_keypad: false,
        })
    );
    assert_eq!(
        TerminalModes::from_wire(2),
        Some(TerminalModes {
            application_cursor: false,
            application_keypad: true,
        })
    );
    assert_eq!(TerminalModes::from_wire(3), Some(modes));
    assert_eq!(TerminalModes::from_wire(4), None);
    assert_eq!(TerminalModes::from_wire(0xff), None);
}
