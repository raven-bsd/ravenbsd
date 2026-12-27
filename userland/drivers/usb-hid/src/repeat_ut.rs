// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the auto-repeat model.

use super::*;

const SETTINGS: RepeatSettings = RepeatSettings {
    delay_ns: 100,
    period_ns: 50,
};

#[test]
fn no_repeat_before_the_delay() {
    let mut repeat = Repeat::new(SETTINGS);
    repeat.press(0x04, 1_000);
    assert_eq!(repeat.tick(1_099), None);
    assert_eq!(repeat.tick(1_100), Some(0x04));
}

#[test]
fn repeats_at_the_period() {
    let mut repeat = Repeat::new(SETTINGS);
    repeat.press(0x04, 0);
    assert_eq!(repeat.tick(100), Some(0x04));
    assert_eq!(repeat.tick(149), None);
    assert_eq!(repeat.tick(150), Some(0x04));
    assert_eq!(repeat.tick(200), Some(0x04));
}

#[test]
fn release_stops_the_repeat() {
    let mut repeat = Repeat::new(SETTINGS);
    repeat.press(0x04, 0);
    repeat.release(0x04);
    assert!(!repeat.active());
    assert_eq!(repeat.tick(1_000), None);
}

#[test]
fn a_new_repeatable_key_replaces_the_held_one() {
    let mut repeat = Repeat::new(SETTINGS);
    repeat.press(0x04, 0);
    repeat.press(0x05, 10);
    assert_eq!(repeat.tick(110), Some(0x05));
}

#[test]
fn a_non_repeatable_press_does_not_cancel_the_held_letter() {
    let mut repeat = Repeat::new(SETTINGS);
    repeat.press(0x04, 0);
    repeat.press(0x00, 10);
    assert_eq!(repeat.tick(100), Some(0x04));
}

#[test]
fn a_zero_period_disables_repetition() {
    let settings = RepeatSettings {
        delay_ns: 0,
        period_ns: 0,
    };
    let mut repeat = Repeat::new(settings);
    repeat.press(0x04, 0);
    assert_eq!(repeat.tick(1_000), None);
}

#[test]
fn named_keys_repeat_as_their_usage() {
    let mut repeat = Repeat::new(SETTINGS);
    repeat.press(0x52, 0); // Up arrow
    assert_eq!(repeat.tick(100), Some(0x52));
    assert_eq!(repeat.usage(), 0x52);
}
