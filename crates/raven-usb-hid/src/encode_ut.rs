// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for terminal key encoding.

use super::*;

const NORMAL: TerminalModes = TerminalModes {
    application_cursor: false,
    application_keypad: false,
};
const APPLICATION: TerminalModes = TerminalModes {
    application_cursor: true,
    application_keypad: true,
};

fn bytes(
    usage: u8,
    layout: Layout,
    modifiers: u8,
    locks: KeyLocks,
    modes: TerminalModes,
) -> KeyBytes {
    encode_usage(usage, layout, modifiers, locks, modes).expect("key should encode")
}

fn none(usage: u8, layout: Layout, modifiers: u8, locks: KeyLocks) -> bool {
    encode_usage(usage, layout, modifiers, locks, NORMAL).is_none()
}

#[test]
fn control_keys_use_terminal_bytes() {
    let locks = KeyLocks::default();
    assert_eq!(bytes(0x28, Layout::Us, 0, locks, NORMAL).as_slice(), b"\r");
    assert_eq!(
        bytes(0x2a, Layout::Us, 0, locks, NORMAL).as_slice(),
        b"\x7f"
    );
    assert_eq!(bytes(0x2b, Layout::Us, 0, locks, NORMAL).as_slice(), b"\t");
    assert_eq!(
        bytes(
            0x2b,
            Layout::Us,
            crate::keymap::LEFT_SHIFT,
            locks,
            NORMAL
        )
        .as_slice(),
        b"\x1b[Z"
    );
    assert_eq!(
        bytes(0x29, Layout::Us, 0, locks, NORMAL).as_slice(),
        b"\x1b"
    );
}

#[test]
fn letters_apply_shift_caps_and_control() {
    use crate::keymap::{LEFT_CTRL, LEFT_SHIFT};
    let none_locks = KeyLocks::default();
    let caps = KeyLocks {
        caps: true,
        ..KeyLocks::default()
    };
    assert_eq!(
        bytes(0x04, Layout::Us, 0, none_locks, NORMAL).as_slice(),
        b"a"
    );
    assert_eq!(
        bytes(0x04, Layout::Us, LEFT_SHIFT, none_locks, NORMAL).as_slice(),
        b"A"
    );
    assert_eq!(
        bytes(0x04, Layout::Us, 0, caps, NORMAL).as_slice(),
        b"A"
    );
    assert_eq!(
        bytes(0x04, Layout::Us, LEFT_SHIFT, caps, NORMAL).as_slice(),
        b"a"
    );
    assert_eq!(
        bytes(0x04, Layout::Us, LEFT_CTRL, none_locks, NORMAL).as_slice(),
        &[0x01]
    );
}

#[test]
fn left_alt_prefixes_escape_and_altgr_has_no_byte() {
    use crate::keymap::{LEFT_ALT, LEFT_SHIFT, RIGHT_ALT};
    let locks = KeyLocks::default();
    assert_eq!(
        bytes(0x04, Layout::Us, LEFT_ALT, locks, NORMAL).as_slice(),
        b"\x1ba"
    );
    assert_eq!(
        bytes(
            0x04,
            Layout::Us,
            LEFT_ALT | LEFT_SHIFT,
            locks,
            NORMAL
        )
        .as_slice(),
        b"\x1bA"
    );
    assert!(none(0x04, Layout::Us, RIGHT_ALT, locks));
}

#[test]
fn navigation_keys_use_normal_xterm_sequences() {
    let locks = KeyLocks::default();
    for (usage, expected) in [
        (0x4f, &b"\x1b[C"[..]),
        (0x50, &b"\x1b[D"[..]),
        (0x51, &b"\x1b[B"[..]),
        (0x52, &b"\x1b[A"[..]),
        (0x4a, &b"\x1b[H"[..]),
        (0x4d, &b"\x1b[F"[..]),
        (0x49, &b"\x1b[2~"[..]),
        (0x4c, &b"\x1b[3~"[..]),
        (0x4b, &b"\x1b[5~"[..]),
        (0x4e, &b"\x1b[6~"[..]),
    ] {
        assert_eq!(
            bytes(usage, Layout::Us, 0, locks, NORMAL).as_slice(),
            expected,
            "usage {usage:#04x}"
        );
    }
}

#[test]
fn modified_navigation_and_function_keys_include_xterm_parameters() {
    use crate::keymap::{LEFT_ALT, LEFT_CTRL, LEFT_SHIFT};
    let locks = KeyLocks::default();
    assert_eq!(
        bytes(0x4f, Layout::Us, LEFT_CTRL, locks, NORMAL).as_slice(),
        b"\x1b[1;5C"
    );
    assert_eq!(
        bytes(0x50, Layout::Us, LEFT_SHIFT, locks, NORMAL).as_slice(),
        b"\x1b[1;2D"
    );
    assert_eq!(
        bytes(0x4a, Layout::Us, LEFT_ALT, locks, NORMAL).as_slice(),
        b"\x1b[1;3H"
    );
    assert_eq!(
        bytes(0x4c, Layout::Us, LEFT_CTRL, locks, NORMAL).as_slice(),
        b"\x1b[3;5~"
    );
    assert_eq!(
        bytes(0x3e, Layout::Us, LEFT_CTRL, locks, NORMAL).as_slice(),
        b"\x1b[15;5~"
    );
    assert_eq!(
        bytes(0x3a, Layout::Us, LEFT_SHIFT, locks, NORMAL).as_slice(),
        b"\x1b[1;2P"
    );
}

#[test]
fn function_keys_use_ss3_or_tilde_sequences() {
    let locks = KeyLocks::default();
    for (usage, expected) in [
        (0x3a, &b"\x1bOP"[..]),
        (0x3b, &b"\x1bOQ"[..]),
        (0x3c, &b"\x1bOR"[..]),
        (0x3d, &b"\x1bOS"[..]),
        (0x3e, &b"\x1b[15~"[..]),
        (0x3f, &b"\x1b[17~"[..]),
        (0x40, &b"\x1b[18~"[..]),
        (0x41, &b"\x1b[19~"[..]),
        (0x42, &b"\x1b[20~"[..]),
        (0x43, &b"\x1b[21~"[..]),
        (0x44, &b"\x1b[23~"[..]),
        (0x45, &b"\x1b[24~"[..]),
    ] {
        assert_eq!(
            bytes(usage, Layout::Us, 0, locks, NORMAL).as_slice(),
            expected,
            "usage {usage:#04x}"
        );
    }
}

#[test]
fn application_cursor_mode_uses_ss3_for_default_cursor_keys() {
    use crate::keymap::LEFT_SHIFT;
    let locks = KeyLocks::default();
    assert_eq!(
        bytes(0x52, Layout::Us, 0, locks, APPLICATION).as_slice(),
        b"\x1bOA"
    );
    assert_eq!(
        bytes(0x50, Layout::Us, 0, locks, APPLICATION).as_slice(),
        b"\x1bOD"
    );
    assert_eq!(
        bytes(0x4a, Layout::Us, 0, locks, APPLICATION).as_slice(),
        b"\x1bOH"
    );
    assert_eq!(
        bytes(0x4d, Layout::Us, 0, locks, APPLICATION).as_slice(),
        b"\x1bOF"
    );
    // Modified cursor keys always use the CSI modifier form.
    assert_eq!(
        bytes(0x52, Layout::Us, LEFT_SHIFT, locks, APPLICATION).as_slice(),
        b"\x1b[1;2A"
    );
    assert_eq!(APPLICATION.encode(), 3);
    assert_eq!(TerminalModes::decode(APPLICATION.encode()), APPLICATION);
    assert_eq!(TerminalModes::from_wire(3), Some(APPLICATION));
    assert_eq!(TerminalModes::from_wire(4), None);
}

#[test]
fn keypad_modes_select_digits_application_sequences_or_navigation() {
    use crate::keymap::LEFT_CTRL;
    let numeric = KeyLocks {
        num_lock: true,
        ..KeyLocks::default()
    };
    let navigation = KeyLocks::default();
    assert_eq!(
        bytes(0x59, Layout::Us, 0, numeric, NORMAL).as_slice(),
        b"1"
    );
    assert_eq!(
        bytes(0x58, Layout::Us, 0, numeric, NORMAL).as_slice(),
        b"\r"
    );
    assert_eq!(
        bytes(0x57, Layout::Us, 0, navigation, NORMAL).as_slice(),
        b"+"
    );
    assert_eq!(
        bytes(0x59, Layout::Us, 0, navigation, NORMAL).as_slice(),
        b"\x1b[F"
    );
    assert_eq!(
        bytes(0x5a, Layout::Us, 0, navigation, NORMAL).as_slice(),
        b"\x1b[B"
    );
    assert_eq!(
        bytes(0x5c, Layout::Us, 0, navigation, NORMAL).as_slice(),
        b"\x1b[D"
    );
    assert_eq!(
        bytes(0x60, Layout::Us, 0, navigation, NORMAL).as_slice(),
        b"\x1b[A"
    );
    assert_eq!(
        bytes(0x63, Layout::Us, 0, navigation, NORMAL).as_slice(),
        b"\x1b[3~"
    );
    assert_eq!(
        bytes(0x59, Layout::Us, LEFT_CTRL, navigation, NORMAL).as_slice(),
        b"\x1b[1;5F"
    );
    assert!(none(0x5d, Layout::Us, 0, navigation));
    assert_eq!(
        bytes(0x59, Layout::Us, 0, numeric, APPLICATION).as_slice(),
        b"\x1bOq"
    );
    assert_eq!(
        bytes(0x58, Layout::Us, 0, numeric, APPLICATION).as_slice(),
        b"\x1bOM"
    );
    assert_eq!(
        bytes(0x54, Layout::Us, 0, numeric, APPLICATION).as_slice(),
        b"\x1bOo"
    );
}

#[test]
fn uk_pound_is_utf8_and_not_latin1() {
    use crate::keymap::LEFT_SHIFT;
    let locks = KeyLocks::default();
    assert_eq!(
        bytes(0x20, Layout::Uk, LEFT_SHIFT, locks, NORMAL).as_slice(),
        &[0xc2, 0xa3]
    );
    assert_eq!(
        bytes(0x20, Layout::Us, LEFT_SHIFT, locks, NORMAL).as_slice(),
        b"#"
    );
    assert_eq!(
        bytes(0x20, Layout::Uk, 0, locks, NORMAL).as_slice(),
        b"3"
    );
}

#[test]
fn modifiers_and_lock_keys_have_no_byte() {
    let locks = KeyLocks::default();
    for usage in [
        0x39,
        0x47,
        0x53,
        0xe0,
        0xe1,
        0xe2,
        0xe3,
        0xe4,
        0xe5,
        0xe6,
        0xe7,
    ] {
        assert!(none(usage, Layout::Us, 0, locks), "usage {usage:#04x}");
    }
}

#[test]
fn lock_bits_follow_the_hid_led_report() {
    assert_eq!(KeyLocks::default().leds(), 0);
    assert_eq!(
        KeyLocks {
            caps: true,
            ..KeyLocks::default()
        }
        .leds(),
        0x02
    );
    assert_eq!(
        KeyLocks {
            num_lock: true,
            ..KeyLocks::default()
        }
        .leds(),
        0x01
    );
    assert_eq!(
        KeyLocks {
            scroll_lock: true,
            ..KeyLocks::default()
        }
        .leds(),
        0x04
    );
    assert_eq!(
        KeyLocks {
            caps: true,
            num_lock: true,
            scroll_lock: true,
        }
        .leds(),
        0x07
    );
}

#[test]
fn encode_event_uses_the_event_translation_context() {
    use crate::keymap::LEFT_SHIFT;
    let event = KeyEvent {
        usage: 0x20,
        pressed: true,
        modifiers: LEFT_SHIFT,
        locks: KeyLocks::default(),
        layout: Layout::Uk,
    };
    assert_eq!(
        encode_event(&event, NORMAL)
            .expect("event")
            .as_slice(),
        &[0xc2, 0xa3]
    );
}
