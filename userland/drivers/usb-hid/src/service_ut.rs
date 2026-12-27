// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the keyboard service.

use core::cell::{Cell, RefCell};

use super::*;
use crate::BOOT_KEYBOARD_DESCRIPTOR;
use crate::SetupPacket;

struct Fake {
    reports: RefCell<[[u8; 8]; 8]>,
    count: Cell<usize>,
    index: Cell<usize>,
    controls: Cell<usize>,
    submits: Cell<usize>,
    present: Cell<bool>,
    fail_led: Cell<bool>,
    led_attempts: Cell<usize>,
    led_written: Cell<usize>,
    led_values: RefCell<[u8; 8]>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            reports: RefCell::new([[0u8; 8]; 8]),
            count: Cell::new(0),
            index: Cell::new(0),
            controls: Cell::new(0),
            submits: Cell::new(0),
            present: Cell::new(true),
            fail_led: Cell::new(false),
            led_attempts: Cell::new(0),
            led_written: Cell::new(0),
            led_values: RefCell::new([0; 8]),
        }
    }
}

impl TransferRing for Fake {
    fn control_out(&mut self, setup: SetupPacket, data: &[u8]) -> Result<(), Error> {
        self.controls.set(self.controls.get().saturating_add(1));
        if setup.request_type == 0x21
            && setup.request == 0x09
            && setup.value == 0x0200
            && setup.length == 1
        {
            let attempt = self.led_attempts.get();
            self.led_attempts.set(attempt.saturating_add(1));
            if self.fail_led.get() {
                return Err(Error::NoDevice);
            }
            if !self.present.get() {
                return Err(Error::NoDevice);
            }
            let written = self.led_written.get();
            if let (Some(slot), Some(&byte)) = (
                self.led_values.borrow_mut().get_mut(written),
                data.first(),
            ) {
                *slot = byte;
            }
            self.led_written.set(written.saturating_add(1));
            return Ok(());
        }
        if self.present.get() {
            Ok(())
        } else {
            Err(Error::NoDevice)
        }
    }

    fn control_in(&mut self, _setup: SetupPacket, _data: &mut [u8]) -> Result<usize, Error> {
        if self.present.get() {
            Ok(0)
        } else {
            Err(Error::NoDevice)
        }
    }

    fn interrupt_in(&mut self, _endpoint: u8, _length: usize) -> Result<(), Error> {
        self.submits.set(self.submits.get().saturating_add(1));
        if self.present.get() {
            Ok(())
        } else {
            Err(Error::NoDevice)
        }
    }

    fn next_report(&mut self) -> Option<[u8; 8]> {
        if !self.present.get() {
            return None;
        }
        let index = self.index.get();
        if index >= self.count.get() {
            return None;
        }
        self.index.set(index.saturating_add(1));
        self.reports.borrow().get(index).copied()
    }
}

fn scripted() -> Fake {
    let fake = Fake::default();
    let reports = [
        [0x00, 0, 0x0b, 0, 0, 0, 0, 0], // h
        [0x00, 0, 0x00, 0, 0, 0, 0, 0],
        [0x00, 0, 0x0c, 0, 0, 0, 0, 0], // i
        [0x00, 0, 0x00, 0, 0, 0, 0, 0],
        [0x02, 0, 0x05, 0, 0, 0, 0, 0], // shift + b
        [0x00, 0, 0x05, 0, 0, 0, 0, 0],
        [0x00, 0, 0x28, 0, 0, 0, 0, 0], // enter
        [0x00, 0, 0x00, 0, 0, 0, 0, 0],
    ];
    for (slot, report) in fake.reports.borrow_mut().iter_mut().zip(reports) {
        *slot = report;
    }
    fake.count.set(reports.len());
    fake
}

#[test]
fn init_selects_boot_protocol_and_primes() {
    let mut service = KeyboardService::new(Fake::default());
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    assert_eq!(service.ring().controls.get(), 3);
    assert_eq!(service.ring().submits.get(), 1);
    assert_eq!(service.ring().led_written.get(), 1);
    assert_eq!(service.ring().led_values.borrow()[0], 0);
    assert_eq!(service.console_len(), 0);
}

#[test]
fn reports_become_console_bytes() {
    let mut service = KeyboardService::new(scripted());
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    for _ in 0..8 {
        let _ = service.poll().expect("poll");
    }
    assert_eq!(service.console_len(), 4);
    let mut out = [0u8; 8];
    assert_eq!(service.read_console(&mut out), 4);
    assert_eq!(&out[..4], b"hiB\r");
    assert_eq!(service.poll(), Ok(0));
    assert_eq!(service.ring().submits.get(), 9);
}

#[test]
fn poll_before_init_is_not_initialized() {
    let mut service = KeyboardService::new(Fake::default());
    assert_eq!(service.poll(), Err(Error::NotInitialized));
}

#[test]
fn a_non_keyboard_descriptor_is_rejected() {
    let mouse = [0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0xc0];
    let mut service = KeyboardService::new(Fake::default());
    assert_eq!(service.init(&mouse), Err(Error::NotAKeyboard));
    assert_eq!(service.ring().controls.get(), 2);
    assert_eq!(service.ring().submits.get(), 0);
    assert_eq!(service.ring().led_attempts.get(), 0);
}

#[test]
fn uk_layout_and_repeat_reach_the_queue() {
    use crate::repeat::RepeatSettings;

    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x02, 0, 0x20, 0, 0, 0, 0, 0]; // UK Shift+3 -> £
    fake.count.set(1);
    let mut service = KeyboardService::with_layout(fake, Layout::Uk);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    service.set_repeat(RepeatSettings {
        delay_ns: 100,
        period_ns: 50,
    });
    assert_eq!(service.poll_at(1_000), Ok(2));
    let mut out = [0u8; 8];
    assert_eq!(service.read_console(&mut out), 2);
    assert_eq!(&out[..2], &[0xc2, 0xa3]);
    assert_eq!(service.tick(1_099), 0);
    assert_eq!(service.tick(1_100), 2);
    assert_eq!(service.read_console(&mut out), 2);
    assert_eq!(&out[..2], &[0xc2, 0xa3]);
    assert_eq!(service.tick(1_149), 0);
    assert_eq!(service.tick(1_150), 2);
    assert_eq!(service.read_console(&mut out), 2);
    assert_eq!(&out[..2], &[0xc2, 0xa3]);
}

#[test]
fn navigation_keys_repeat_as_terminal_sequences() {
    use crate::repeat::RepeatSettings;

    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x00, 0, 0x52, 0, 0, 0, 0, 0]; // Up arrow
    fake.reports.borrow_mut()[1] = [0x00, 0, 0x00, 0, 0, 0, 0, 0]; // release
    fake.count.set(2);
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    service.set_repeat(RepeatSettings {
        delay_ns: 100,
        period_ns: 50,
    });
    assert_eq!(service.poll_at(0), Ok(3));
    let mut out = [0u8; 8];
    assert_eq!(service.read_console(&mut out), 3);
    assert_eq!(&out[..3], b"\x1b[A");
    assert_eq!(service.tick(99), 0);
    assert_eq!(service.tick(100), 3);
    assert_eq!(service.read_console(&mut out), 3);
    assert_eq!(&out[..3], b"\x1b[A");
    assert_eq!(service.poll_at(110), Ok(0));
    assert_eq!(service.tick(1_000), 0);
}

#[test]
fn modifier_changes_affect_repeat_encoding() {
    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x00, 0, 0x04, 0, 0, 0, 0, 0]; // a
    fake.reports.borrow_mut()[1] = [0x02, 0, 0x04, 0, 0, 0, 0, 0]; // Shift pressed while a is held
    fake.reports.borrow_mut()[2] = [0x00, 0, 0x04, 0, 0, 0, 0, 0]; // Shift released while a is held
    fake.count.set(3);
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    assert_eq!(service.poll_at(0), Ok(1));
    let mut out = [0u8; 8];
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'a');
    assert_eq!(service.poll_at(10), Ok(0));
    assert_eq!(service.tick(500_000_000), 1);
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'A');
    assert_eq!(service.poll_at(510_000_000), Ok(0));
    assert_eq!(service.tick(550_000_000), 1);
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'a');
}

#[test]
fn caps_lock_toggle_does_not_replace_a_held_repeat_key() {
    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x00, 0, 0x04, 0, 0, 0, 0, 0]; // a
    fake.reports.borrow_mut()[1] = [0x00, 0, 0x04, 0x39, 0, 0, 0, 0]; // Caps Lock while a is held
    fake.count.set(2);
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    assert_eq!(service.poll_at(0), Ok(1));
    let mut out = [0u8; 8];
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'a');
    assert_eq!(service.poll_at(10), Ok(0));
    assert_eq!(service.tick(500_000_000), 1);
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'A');
}

#[test]
fn poll_and_tick_uses_one_timestamp_for_input_and_repeat() {
    use crate::repeat::RepeatSettings;

    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x00, 0, 0x04, 0, 0, 0, 0, 0];
    fake.count.set(1);
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    service.set_repeat(RepeatSettings {
        delay_ns: 100,
        period_ns: 50,
    });
    assert_eq!(service.poll_and_tick(0), Ok(1));
    let mut out = [0u8; 8];
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'a');
    assert_eq!(service.poll_and_tick(99), Ok(0));
    assert_eq!(service.poll_and_tick(100), Ok(1));
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'a');
}

#[test]
fn terminal_modes_reach_encoder_and_repeat() {
    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x00, 0, 0x52, 0, 0, 0, 0, 0]; // Up arrow
    fake.count.set(1);
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    let modes = TerminalModes {
        application_cursor: true,
        application_keypad: true,
    };
    service.set_terminal_modes(modes);
    assert_eq!(service.terminal_modes(), modes);
    assert_eq!(service.poll_at(0), Ok(3));
    let mut out = [0u8; 8];
    assert_eq!(service.read_console(&mut out), 3);
    assert_eq!(&out[..3], b"\x1bOA");
    assert_eq!(service.tick(500_000_000), 3);
    assert_eq!(service.read_console(&mut out), 3);
    assert_eq!(&out[..3], b"\x1bOA");
}

#[test]
fn application_keypad_encodes_keypad_digits_without_num_lock() {
    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x00, 0, 0x59, 0, 0, 0, 0, 0]; // keypad 1
    fake.count.set(1);
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    service.set_terminal_modes(TerminalModes {
        application_cursor: false,
        application_keypad: true,
    });
    assert_eq!(service.poll_at(0), Ok(3));
    let mut out = [0u8; 8];
    assert_eq!(service.read_console(&mut out), 3);
    assert_eq!(&out[..3], b"\x1bOq");
}

#[test]
fn detach_releases_stuck_keys_and_stops_repeat() {
    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x02, 0, 0x04, 0, 0, 0, 0, 0]; // shift+a
    fake.count.set(1);
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    assert_eq!(service.poll_at(0), Ok(1));
    let mut out = [0u8; 4];
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'A');
    assert_eq!(service.tick(500_000_000), 1);
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'A');
    assert!(service.repeat().active());

    let releases = service.detach();
    assert_eq!(releases.count, 2);
    let mut shift = false;
    let mut key = false;
    for event in releases.iter() {
        assert!(!event.pressed);
        assert_eq!(event.modifiers, 0);
        assert_eq!(event.locks, KeyLocks::default());
        assert_eq!(event.layout, Layout::Us);
        shift |= event.usage == 0xe1;
        key |= event.usage == 0x04;
    }
    assert!(shift);
    assert!(key);
    assert!(!service.is_attached());
    assert!(!service.repeat().active());
    assert_eq!(service.tick(1_000_000_000), 0);
    assert_eq!(service.keyboard().keyboard().modifiers(), 0);
    assert!(!service.keyboard().keyboard().caps());
    assert!(!service.keyboard().keyboard().num_lock());
    assert!(!service.keyboard().keyboard().scroll_lock());
    assert_eq!(service.poll(), Err(Error::NotInitialized));
    assert_eq!(service.detach().count, 0);
}

#[test]
fn init_after_detach_reenumerates_and_clears_stale_modifiers() {
    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x02, 0, 0x04, 0, 0, 0, 0, 0]; // shift+a
    fake.reports.borrow_mut()[1] = [0x00, 0, 0x05, 0, 0, 0, 0, 0]; // b
    fake.count.set(2);
    let mut service = KeyboardService::with_layout(fake, Layout::Uk);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    assert_eq!(service.poll_at(0), Ok(1));
    let _ = service.detach();
    let mut out = [0u8; 4];
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'A');

    service.ring_mut().present.set(false);
    assert_eq!(
        service.init(&BOOT_KEYBOARD_DESCRIPTOR),
        Err(Error::NoDevice)
    );
    assert!(!service.is_attached());
    assert_eq!(service.ring().controls.get(), 4);
    assert_eq!(service.ring().submits.get(), 2);

    service.ring_mut().present.set(true);
    service.ring_mut().index.set(1);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    assert!(service.is_attached());
    assert_eq!(service.keyboard().keyboard().layout(), Layout::Uk);
    assert_eq!(service.ring().controls.get(), 7);
    assert_eq!(service.ring().submits.get(), 3);
    assert_eq!(service.ring().led_written.get(), 2);
    assert_eq!(&service.ring().led_values.borrow()[..2], &[0, 0]);
    assert_eq!(service.poll_at(10), Ok(1));
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'b');
    assert_eq!(service.keyboard().keyboard().modifiers(), 0);
    assert!(!service.keyboard().keyboard().shift());
    assert_eq!(service.ring().controls.get(), 7);
    assert_eq!(service.ring().submits.get(), 4);
}

#[test]
fn lock_changes_sync_the_led_mask_and_deduplicate() {
    let fake = Fake::default();
    let reports = [
        [0x00, 0, 0x39, 0, 0, 0, 0, 0], // Caps Lock on -> bit 1
        [0x00, 0, 0x00, 0, 0, 0, 0, 0],
        [0x00, 0, 0x53, 0, 0, 0, 0, 0], // Num Lock on -> bit 0
        [0x00, 0, 0x00, 0, 0, 0, 0, 0],
        [0x00, 0, 0x47, 0, 0, 0, 0, 0], // Scroll Lock on -> bit 2
        [0x00, 0, 0x00, 0, 0, 0, 0, 0],
        [0x00, 0, 0x39, 0, 0, 0, 0, 0], // Caps Lock off
        [0x00, 0, 0x00, 0, 0, 0, 0, 0],
    ];
    for (slot, report) in fake.reports.borrow_mut().iter_mut().zip(reports) {
        *slot = report;
    }
    fake.count.set(reports.len());
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    for _ in 0..8 {
        assert_eq!(service.poll(), Ok(0));
    }
    assert_eq!(service.ring().led_written.get(), 5);
    assert_eq!(
        &service.ring().led_values.borrow()[..5],
        &[0x00, 0x02, 0x03, 0x07, 0x05]
    );
    assert_eq!(service.ring().controls.get(), 7);
    assert_eq!(service.poll(), Ok(0));
    assert_eq!(service.ring().controls.get(), 7);
}

#[test]
fn led_output_failure_keeps_input_and_retries_later() {
    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x00, 0, 0x04, 0, 0, 0, 0, 0];
    fake.count.set(1);
    fake.fail_led.set(true);
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    assert!(service.is_attached());
    assert_eq!(service.ring().led_attempts.get(), 1);
    assert_eq!(service.ring().led_written.get(), 0);

    service.ring().fail_led.set(false);
    assert_eq!(service.poll(), Ok(1));
    let mut out = [0u8; 2];
    assert_eq!(service.read_console(&mut out), 1);
    assert_eq!(out[0], b'a');
    assert_eq!(service.ring().led_attempts.get(), 2);
    assert_eq!(service.ring().led_written.get(), 1);
    assert_eq!(service.ring().led_values.borrow()[0], 0);
    assert_eq!(service.poll(), Ok(0));
    assert_eq!(service.ring().led_attempts.get(), 2);
}

#[test]
fn reconnect_resends_the_initial_led_mask() {
    let fake = Fake::default();
    fake.reports.borrow_mut()[0] = [0x00, 0, 0x39, 0, 0, 0, 0, 0];
    fake.reports.borrow_mut()[1] = [0x00, 0, 0x00, 0, 0, 0, 0, 0];
    fake.count.set(2);
    let mut service = KeyboardService::new(fake);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    assert_eq!(service.poll(), Ok(0));
    assert_eq!(&service.ring().led_values.borrow()[..2], &[0, 2]);
    let _ = service.detach();
    assert_eq!(service.ring().led_attempts.get(), 2);

    service.ring_mut().index.set(1);
    assert_eq!(service.init(&BOOT_KEYBOARD_DESCRIPTOR), Ok(()));
    assert_eq!(service.ring().led_attempts.get(), 3);
    assert_eq!(&service.ring().led_values.borrow()[..3], &[0, 2, 0]);
}
