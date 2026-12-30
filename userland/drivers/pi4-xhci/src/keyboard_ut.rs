// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use core::cell::Cell;
use usb_hid::{BOOT_KEYBOARD_DESCRIPTOR, RepeatSettings, SetupPacket, TerminalModes};

#[derive(Default)]
struct Transport {
    report: Option<[u8; 8]>,
    submissions: usize,
}

impl TransferRing for Transport {
    fn control_out(&mut self, _: SetupPacket, _: &[u8]) -> Result<(), HidError> {
        Ok(())
    }

    fn control_in(&mut self, _: SetupPacket, _: &mut [u8]) -> Result<usize, HidError> {
        Ok(0)
    }

    fn interrupt_in(&mut self, _: u8, length: usize) -> Result<(), HidError> {
        assert_eq!(length, 8);
        self.submissions += 1;
        Ok(())
    }

    fn next_report(&mut self) -> Option<[u8; 8]> {
        self.report.take()
    }
}

#[test]
fn idle_polls_skip_mode_reads_and_repeats_pick_up_mode_changes() {
    let mut service = KeyboardService::new(Transport::default());
    service.init(&BOOT_KEYBOARD_DESCRIPTOR).unwrap();
    service.set_repeat(RepeatSettings {
        delay_ns: 20_000_000,
        period_ns: 1_000_000_000,
    });
    let now = Cell::new(0);
    let mut reads = Vec::new();
    let mut output = Vec::new();
    serve_console(
        &mut service,
        |ring| {
            if now.get() == 250_000_000 {
                ring.report = Some([0, 0, 0x52, 0, 0, 0, 0, 0]);
            }
            Ok(now.get() < 500_000_000)
        },
        |bytes| output.push(bytes.to_vec()),
        || {
            reads.push(now.get());
            TerminalModes {
                application_cursor: now.get() >= 270_000_000,
                application_keypad: false,
            }
        },
        || now.get(),
        |ns| now.set(now.get() + ns),
    )
    .unwrap();
    assert_eq!(reads, [250_000_000, 270_000_000]);
    assert_eq!(output, [b"\x1b[A".to_vec(), b"\x1bOA".to_vec()]);
}

#[test]
fn disconnect_during_held_key_clears_state() {
    let mut service = KeyboardService::new(Transport::default());
    let mut output = Vec::new();
    for modifier in [2, 0] {
        service.init(&BOOT_KEYBOARD_DESCRIPTOR).unwrap();
        service.ring_mut().report = Some([modifier, 0, 4, 0, 0, 0, 0, 0]);
        let now = Cell::new(0);
        let mut checks = Vec::new();
        serve_console(
            &mut service,
            |_| {
                checks.push(now.get());
                Ok(now.get() < 250_000_000)
            },
            |bytes| output.push((now.get(), bytes.to_vec())),
            TerminalModes::default,
            || now.get(),
            |ns| {
                assert_eq!(ns, 10_000_000);
                now.set(now.get() + ns);
                assert!(now.get() <= 250_000_000);
            },
        )
        .unwrap();
        assert_eq!(checks, [0, 250_000_000]);
        let releases = service.detach();
        assert_eq!(releases.count, if modifier == 2 { 2 } else { 1 });
        assert!(releases.iter().all(|event| !event.pressed));
        assert_eq!(service.tick(1_000_000_000), 0);
        assert_eq!(service.keyboard().keyboard().modifiers(), 0);
    }
    assert_eq!(output, [(0, vec![b'A']), (0, vec![b'a'])]);
    assert_eq!(service.ring().submissions, 4);
}

#[test]
fn serve_console_drives_typematic_repeat_from_the_injected_clock() {
    let mut service = KeyboardService::new(Transport::default());
    service.init(&BOOT_KEYBOARD_DESCRIPTOR).unwrap();
    service.ring_mut().report = Some([0, 0, 0x04, 0, 0, 0, 0, 0]);
    service.set_repeat(RepeatSettings {
        delay_ns: 20_000_000,
        period_ns: 1_000_000_000,
    });
    let now = Cell::new(0);
    let mut output = Vec::new();
    serve_console(
        &mut service,
        |_| Ok(now.get() < 250_000_000),
        |bytes| output.push((now.get(), bytes.to_vec())),
        TerminalModes::default,
        || now.get(),
        |ns| now.set(now.get() + ns),
    )
    .unwrap();
    assert_eq!(
        output,
        [(0, vec![b'a']), (20_000_000, vec![b'a'])]
    );
    assert_eq!(service.ring().submissions, 2);
}

#[test]
fn serve_console_applies_application_terminal_modes() {
    let mut service = KeyboardService::new(Transport::default());
    service.init(&BOOT_KEYBOARD_DESCRIPTOR).unwrap();
    service.ring_mut().report = Some([0, 0, 0x52, 0, 0, 0, 0, 0]); // Up arrow
    let now = Cell::new(0);
    let mut output = Vec::new();
    let modes = TerminalModes {
        application_cursor: true,
        application_keypad: false,
    };
    serve_console(
        &mut service,
        |_| Ok(now.get() < 10_000_000),
        |bytes| output.push(bytes.to_vec()),
        || modes,
        || now.get(),
        |ns| now.set(now.get() + ns),
    )
    .unwrap();
    assert_eq!(output, [b"\x1bOA".to_vec()]);
}
