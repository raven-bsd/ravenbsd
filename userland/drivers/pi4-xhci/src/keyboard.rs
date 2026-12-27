// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pi keyboard service with injectable attachment check, console and clock.

use alloc::string::{String, ToString};
use usb_hid::{Error as HidError, KeyboardService, TerminalModes, TransferRing};

/// Retain the polling fallback until VL805 interrupt delivery is verified.
pub(crate) fn serve_console<R: TransferRing>(
    service: &mut KeyboardService<R>,
    mut connected: impl FnMut(&mut R) -> Result<bool, String>,
    mut push: impl FnMut(&[u8]),
    mut read_modes: impl FnMut() -> TerminalModes,
    mut now_ns: impl FnMut() -> u64,
    mut sleep: impl FnMut(u64),
) -> Result<(), String> {
    let mut ticks = 0u32;
    loop {
        let now = now_ns();
        if ticks.is_multiple_of(25) && !connected(service.ring_mut())? {
            return Ok(());
        }
        ticks = ticks.wrapping_add(1);
        service.set_terminal_modes(read_modes());
        if let Err(error) = service.poll_and_tick(now) {
            if matches!(error, HidError::NoDevice | HidError::NotInitialized) {
                return Ok(());
            }
            return Err(hid_text(error));
        }
        let mut console = [0u8; 8];
        let count = service.read_console(&mut console);
        if count > 0 {
            push(console.get(..count).unwrap_or(&[]));
        }
        sleep(10_000_000);
    }
}

pub(crate) fn hid_text(error: HidError) -> String {
    match error {
        HidError::TooShort => "HID descriptor too short".to_string(),
        HidError::BadItem => "HID descriptor item is bad".to_string(),
        HidError::NotAKeyboard => "HID device is not a boot keyboard".to_string(),
        HidError::ShortReport => "HID report is short".to_string(),
        HidError::NotInitialized => "HID service is not initialized".to_string(),
        HidError::NoDevice => "HID transport failed".to_string(),
    }
}

#[cfg(test)]
#[path = "keyboard_ut.rs"]
mod tests;
