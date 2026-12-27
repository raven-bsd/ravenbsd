// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the boot report decoder.

use super::*;
use crate::encode::{KeyBytes, KeyLocks, TerminalModes, encode_event};

const MODES: TerminalModes = TerminalModes {
    application_cursor: false,
    application_keypad: false,
};

fn report(modifiers: u8, keys: [u8; 6]) -> BootReport {
    BootReport { modifiers, keys }
}

fn keys(values: &[u8]) -> [u8; 6] {
    let mut keys = [0u8; 6];
    for (slot, value) in keys.iter_mut().zip(values.iter().copied()) {
        *slot = value;
    }
    keys
}

fn encoded(event: &KeyEvent) -> Option<KeyBytes> {
    encode_event(event, MODES)
}

#[test]
fn from_bytes_reads_modifiers_and_keys() {
    let decoded = BootReport::from_bytes(&[0x02, 0x00, 0x04, 0x05, 0, 0, 0, 0]).expect("report");
    assert_eq!(decoded.modifiers, 0x02);
    assert_eq!(decoded.keys, [0x04, 0x05, 0, 0, 0, 0]);
    assert_eq!(
        BootReport::from_bytes(&[0; 7]),
        Err(crate::Error::ShortReport)
    );
}

#[test]
fn press_and_release_carry_translation_context() {
    let mut keyboard = Keyboard::new();
    let pressed = keyboard.update(&report(0, keys(&[0x04])));
    assert_eq!(pressed.count, 1);
    assert_eq!(
        pressed.events[0],
        KeyEvent {
            usage: 0x04,
            pressed: true,
            modifiers: 0,
            locks: KeyLocks::default(),
            layout: Layout::Us,
        }
    );
    assert_eq!(
        encoded(&pressed.events[0])
            .expect("pressed")
            .as_slice(),
        b"a"
    );
    let released = keyboard.update(&report(0, keys(&[])));
    assert_eq!(released.count, 1);
    assert_eq!(
        released.events[0],
        KeyEvent {
            usage: 0x04,
            pressed: false,
            modifiers: 0,
            locks: KeyLocks::default(),
            layout: Layout::Us,
        }
    );
}

#[test]
fn shift_is_carried_into_the_key_translation() {
    let mut keyboard = Keyboard::new();
    let events = keyboard.update(&report(0x02, keys(&[0x04])));
    assert_eq!(events.count, 2);
    assert_eq!(events.events[0].usage, 0xe1);
    assert_eq!(events.events[1].modifiers, 0x02);
    assert_eq!(
        encoded(&events.events[1]).expect("shift+a").as_slice(),
        b"A"
    );
}

#[test]
fn caps_lock_toggles_on_press_before_sibling_keys() {
    let mut keyboard = Keyboard::new();
    let _ = keyboard.update(&report(0, keys(&[0x39])));
    assert!(keyboard.caps());
    assert!(keyboard.locks().caps);
    let _ = keyboard.update(&report(0, keys(&[])));
    let events = keyboard.update(&report(0, keys(&[0x04])));
    assert!(events.events[0].locks.caps);
    assert_eq!(encoded(&events.events[0]).expect("caps+a").as_slice(), b"A");
}

#[test]
fn scroll_lock_toggles_on_press() {
    let mut keyboard = Keyboard::new();
    let _ = keyboard.update(&report(0, keys(&[0x47])));
    assert!(keyboard.scroll_lock());
    assert_eq!(keyboard.locks().leds(), 0x04);
    let _ = keyboard.update(&report(0, keys(&[])));
    let events = keyboard.update(&report(0, keys(&[0x47])));
    assert!(!keyboard.scroll_lock());
    assert!(!events.events[0].locks.scroll_lock);
}

#[test]
fn control_maps_letters_to_control_codes() {
    let mut keyboard = Keyboard::new();
    let events = keyboard.update(&report(0x01, keys(&[0x04])));
    assert_eq!(
        encoded(&events.events[1]).expect("ctrl+a").as_slice(),
        &[0x01]
    );
}

#[test]
fn a_rollover_report_is_ignored() {
    let mut keyboard = Keyboard::new();
    let _ = keyboard.update(&report(0, keys(&[0x04])));
    let ignored = keyboard.update(&report(0, [0x01; 6]));
    assert_eq!(ignored.count, 0);
    let released = keyboard.update(&report(0, keys(&[])));
    assert_eq!(released.events[0].usage, 0x04);
}

#[test]
fn a_reordered_report_does_not_churn() {
    let mut keyboard = Keyboard::new();
    let first = keyboard.update(&report(0, keys(&[0x04, 0x05])));
    assert_eq!(first.count, 2);
    let second = keyboard.update(&report(0, keys(&[0x05, 0x04])));
    assert_eq!(second.count, 0);
}

#[test]
fn modifier_release_is_an_event() {
    let mut keyboard = Keyboard::new();
    let _ = keyboard.update(&report(0x02, keys(&[0x04])));
    let events = keyboard.update(&report(0, keys(&[0x04])));
    assert_eq!(events.count, 1);
    assert_eq!(
        events.events[0],
        KeyEvent {
            usage: 0xe1,
            pressed: false,
            modifiers: 0,
            locks: KeyLocks::default(),
            layout: Layout::Us,
        }
    );
    assert!(encoded(&events.events[0]).is_none());
}

#[test]
fn the_layout_selects_the_uk_iso_keys() {
    let mut keyboard = Keyboard::with_layout(Layout::Uk);
    assert_eq!(keyboard.layout(), Layout::Uk);
    let events = keyboard.update(&report(0x02, keys(&[0x20])));
    assert_eq!(events.events[1].layout, Layout::Uk);
    assert_eq!(
        encoded(&events.events[1]).expect("uk pound").as_slice(),
        &[0xc2, 0xa3]
    );
    keyboard.set_layout(Layout::Us);
    let _ = keyboard.update(&report(0, keys(&[])));
    let events = keyboard.update(&report(0x02, keys(&[0x20])));
    assert_eq!(
        encoded(&events.events[1]).expect("us hash").as_slice(),
        b"#"
    );
}

#[test]
fn num_lock_toggles_before_the_keypad_mapping() {
    let mut keyboard = Keyboard::new();
    let _ = keyboard.update(&report(0, keys(&[0x53])));
    assert!(keyboard.num_lock());
    let _ = keyboard.update(&report(0, keys(&[])));
    let events = keyboard.update(&report(0, keys(&[0x59])));
    assert_eq!(
        encoded(&events.events[0]).expect("keypad 1").as_slice(),
        b"1"
    );
    let _ = keyboard.update(&report(0, keys(&[])));
    let _ = keyboard.update(&report(0, keys(&[0x53])));
    assert!(!keyboard.num_lock());
    let _ = keyboard.update(&report(0, keys(&[])));
    let events = keyboard.update(&report(0, keys(&[0x59])));
    assert_eq!(
        encoded(&events.events[0])
            .expect("keypad End")
            .as_slice(),
        b"\x1b[F"
    );
}

#[test]
fn alt_and_altgr_are_tracked_and_alt_encodes_escape_prefix() {
    let mut keyboard = Keyboard::new();
    let events = keyboard.update(&report(0x40, keys(&[0x04])));
    assert!(keyboard.altgr());
    assert!(encoded(&events.events[1]).is_none());
    let _ = keyboard.update(&report(0, keys(&[])));
    assert!(!keyboard.altgr());
    let events = keyboard.update(&report(0x04, keys(&[0x04])));
    assert!(keyboard.alt());
    assert_eq!(
        encoded(&events.events[1]).expect("alt+a").as_slice(),
        b"\x1ba"
    );
    assert!(!keyboard.shift());
    assert!(!keyboard.control());
}
