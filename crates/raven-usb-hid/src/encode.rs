// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Terminal key encoding shared by USB and Bluetooth keyboard services.
//!
//! The behaviour follows the permissive FreeBSD `sys/teken` normal/application key tables
//! (`teken_get_sequence`) and NetBSD `sys/dev/wscons/wsemul_vt100_keys.c`. Key usages are kept
//! separate from transport reports so every keyboard path encodes the same terminal sequences.

use crate::keymap::{
    CAPS_LOCK, LEFT_ALT, Layout, NUM_LOCK, SCROLL_LOCK, char_for_usage, control, is_modifier, shift,
};
use crate::report::KeyEvent;

/// Maximum bytes in one encoded key sequence (Alt + longest CSI sequence).
pub const MAX_KEY_BYTES: usize = 8;

/// Keyboard lock state. The LED bit order is the USB HID boot-keyboard output report:
/// bit 0 Num Lock, bit 1 Caps Lock, bit 2 Scroll Lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyLocks {
    /// Caps Lock is active.
    pub caps: bool,
    /// Num Lock is active.
    pub num_lock: bool,
    /// Scroll Lock is active.
    pub scroll_lock: bool,
}

impl KeyLocks {
    /// Encode the USB HID boot-keyboard LED output byte.
    #[must_use]
    pub const fn leds(self) -> u8 {
        (self.num_lock as u8) | ((self.caps as u8) << 1) | ((self.scroll_lock as u8) << 2)
    }
}

/// Terminal input modes that change key encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalModes {
    /// DECCKM: cursor keys send `ESC O A` instead of `ESC [ A`.
    pub application_cursor: bool,
    /// DECPAM/DECKPAM: numeric keypad sends `ESC O p`-style sequences.
    pub application_keypad: bool,
}

impl TerminalModes {
    /// Encode the mode bits for the `kbd:modes` console notification.
    #[must_use]
    pub const fn encode(self) -> u8 {
        (self.application_cursor as u8) | ((self.application_keypad as u8) << 1)
    }

    /// Decode the mode bits from the `kbd:modes` console notification.
    #[must_use]
    pub const fn decode(byte: u8) -> Self {
        Self {
            application_cursor: byte & 1 != 0,
            application_keypad: byte & 2 != 0,
        }
    }
}

/// A bounded encoded key sequence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyBytes {
    bytes: [u8; MAX_KEY_BYTES],
    len: u8,
}

impl KeyBytes {
    /// An empty sequence.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: [0; MAX_KEY_BYTES],
            len: 0,
        }
    }

    /// Append one byte, returning `None` when the bounded buffer is full.
    pub fn push(&mut self, byte: u8) -> Option<()> {
        let slot = self.bytes.get_mut(usize::from(self.len))?;
        *slot = byte;
        self.len = self.len.saturating_add(1);
        Some(())
    }

    /// Append a byte slice, returning `None` when the sequence would overflow.
    pub fn extend(&mut self, bytes: &[u8]) -> Option<()> {
        for &byte in bytes {
            self.push(byte)?;
        }
        Some(())
    }

    /// Encoded bytes.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.len)).unwrap_or(&[])
    }

    /// Encoded length.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// True when no bytes are encoded.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Encode one key event under the current terminal modes.
#[must_use]
pub fn encode_event(event: &KeyEvent, modes: TerminalModes) -> Option<KeyBytes> {
    encode_usage(
        event.usage,
        event.layout,
        event.modifiers,
        event.locks,
        modes,
    )
}

/// Encode one HID keyboard usage for the active layout, modifiers, locks and terminal modes.
///
/// Modifier and lock usages have no terminal byte sequence. Named keys use xterm/teken normal
/// or application-mode sequences; printable and control keys use the layout plus an ESC prefix
/// for Left Alt (Meta). Right Alt/AltGr is reserved for level-3 characters and yields no byte
/// for the US/UK maps.
#[must_use]
pub fn encode_usage(
    usage: u8,
    layout: Layout,
    modifiers: u8,
    locks: KeyLocks,
    modes: TerminalModes,
) -> Option<KeyBytes> {
    if is_modifier(usage) || matches!(usage, CAPS_LOCK | NUM_LOCK | SCROLL_LOCK) {
        return None;
    }
    if let Some(bytes) = named_sequence(usage, modifiers, locks, modes) {
        return Some(bytes);
    }
    if crate::keymap::altgr(modifiers) {
        return None;
    }
    let character = char_for_usage(
        layout,
        usage,
        modifiers & !LEFT_ALT,
        locks.caps,
        locks.num_lock,
    )?;
    let mut out = KeyBytes::new();
    if crate::keymap::alt(modifiers) {
        out.push(0x1b)?;
    }
    if character.is_ascii() {
        out.push(character as u8)?;
    } else {
        let mut buffer = [0u8; 4];
        let text = character.encode_utf8(&mut buffer);
        out.extend(text.as_bytes())?;
    }
    Some(out)
}

fn named_sequence(
    usage: u8,
    modifiers: u8,
    locks: KeyLocks,
    modes: TerminalModes,
) -> Option<KeyBytes> {
    if let Some(bytes) = keypad_sequence(usage, modifiers, locks, modes) {
        return bytes;
    }
    match usage {
        // Shift+Tab is BackTab in every terminal mode.
        0x2b if shift(modifiers) => sequence(b"\x1b[Z"),
        0x4f => cursor_sequence('C', modifiers, modes.application_cursor),
        0x50 => cursor_sequence('D', modifiers, modes.application_cursor),
        0x51 => cursor_sequence('B', modifiers, modes.application_cursor),
        0x52 => cursor_sequence('A', modifiers, modes.application_cursor),
        0x49 => tilde_sequence(2, modifiers),
        0x4a => home_end_sequence('H', modifiers, modes.application_cursor),
        0x4b => tilde_sequence(5, modifiers),
        0x4c => tilde_sequence(3, modifiers),
        0x4d => home_end_sequence('F', modifiers, modes.application_cursor),
        0x4e => tilde_sequence(6, modifiers),
        0x3a..=0x45 => function_sequence(usage, modifiers),
        _ => None,
    }
}

fn keypad_sequence(
    usage: u8,
    modifiers: u8,
    locks: KeyLocks,
    modes: TerminalModes,
) -> Option<Option<KeyBytes>> {
    let keypad = matches!(usage, 0x54..=0x63 | 0x67);
    if !keypad {
        return None;
    }
    // ESC = / DECPAM: keypad sends SS3 sequences regardless of Num Lock.
    if modes.application_keypad {
        let final_byte = match usage {
            0x54 => b'o', // /
            0x55 => b'j', // *
            0x56 => b'm', // -
            0x57 => b'k', // +
            0x58 => b'M', // Enter
            0x59 => b'q', // 1
            0x5a => b'r', // 2
            0x5b => b's', // 3
            0x5c => b't', // 4
            0x5d => b'u', // 5
            0x5e => b'v', // 6
            0x5f => b'w', // 7
            0x60 => b'x', // 8
            0x61 => b'y', // 9
            0x62 => b'p', // 0
            0x63 => b'n', // .
            0x67 => b'X', // =
            _ => return Some(None),
        };
        let _ = modifiers;
        return Some(sequence(&[0x1b, b'O', final_byte]));
    }
    if !locks.num_lock && matches!(usage, 0x59..=0x63) {
        let navigation = match usage {
            0x59 => 0x4d, // End
            0x5a => 0x51, // Down
            0x5b => 0x4e, // PageDown
            0x5c => 0x50, // Left
            0x5d => return Some(None), // Keypad 5 has no standalone sequence.
            0x5e => 0x4f, // Right
            0x5f => 0x4a, // Home
            0x60 => 0x52, // Up
            0x61 => 0x4b, // PageUp
            0x62 => 0x49, // Insert
            0x63 => 0x4c, // Delete
            _ => return Some(None),
        };
        return Some(named_sequence(navigation, modifiers, locks, modes));
    }
    // Numeric keypad in numeric mode uses the ASCII map.
    Some(None)
}

fn cursor_sequence(final_byte: char, modifiers: u8, application: bool) -> Option<KeyBytes> {
    let parameter = modifier_parameter(modifiers);
    if parameter == 1 {
        if application {
            let mut out = KeyBytes::new();
            out.extend(&[0x1b, b'O'])?;
            out.push(final_byte as u8)?;
            Some(out)
        } else {
            let mut out = KeyBytes::new();
            out.extend(&[0x1b, b'['])?;
            out.push(final_byte as u8)?;
            Some(out)
        }
    } else {
        csi_modifier(1, parameter, final_byte as u8)
    }
}

fn home_end_sequence(final_byte: char, modifiers: u8, application: bool) -> Option<KeyBytes> {
    if modifier_parameter(modifiers) == 1 {
        let mut out = KeyBytes::new();
        out.extend(if application {
            &[0x1b, b'O']
        } else {
            &[0x1b, b'[']
        })?;
        out.push(final_byte as u8)?;
        Some(out)
    } else {
        cursor_sequence(final_byte, modifiers, application)
    }
}

fn tilde_sequence(number: u8, modifiers: u8) -> Option<KeyBytes> {
    let parameter = modifier_parameter(modifiers);
    if parameter == 1 {
        let mut out = KeyBytes::new();
        out.extend(b"\x1b[")?;
        push_decimal(&mut out, number)?;
        out.push(b'~')?;
        Some(out)
    } else {
        csi_tilde(number, parameter)
    }
}

fn function_sequence(usage: u8, modifiers: u8) -> Option<KeyBytes> {
    let parameter = modifier_parameter(modifiers);
    match usage {
        0x3a..=0x3d => {
            let final_byte = b'P' + (usage - 0x3a);
            if parameter == 1 {
                sequence(&[0x1b, b'O', final_byte])
            } else {
                csi_modifier(1, parameter, final_byte)
            }
        }
        0x3e => tilde_sequence(15, modifiers),
        0x3f => tilde_sequence(17, modifiers),
        0x40 => tilde_sequence(18, modifiers),
        0x41 => tilde_sequence(19, modifiers),
        0x42 => tilde_sequence(20, modifiers),
        0x43 => tilde_sequence(21, modifiers),
        0x44 => tilde_sequence(23, modifiers),
        0x45 => tilde_sequence(24, modifiers),
        _ => None,
    }
}

fn modifier_parameter(modifiers: u8) -> u8 {
    1 + u8::from(shift(modifiers))
        + (u8::from(crate::keymap::alt(modifiers)) << 1)
        + (u8::from(control(modifiers)) << 2)
}

fn csi_modifier(number: u8, parameter: u8, final_byte: u8) -> Option<KeyBytes> {
    let mut out = KeyBytes::new();
    out.extend(b"\x1b[")?;
    push_decimal(&mut out, number)?;
    out.push(b';')?;
    push_decimal(&mut out, parameter)?;
    out.push(final_byte)?;
    Some(out)
}

fn csi_tilde(number: u8, parameter: u8) -> Option<KeyBytes> {
    let mut out = KeyBytes::new();
    out.extend(b"\x1b[")?;
    push_decimal(&mut out, number)?;
    out.push(b';')?;
    push_decimal(&mut out, parameter)?;
    out.push(b'~')?;
    Some(out)
}

fn push_decimal(out: &mut KeyBytes, value: u8) -> Option<()> {
    if value >= 100 {
        out.push(b'0' + value / 100)?;
    }
    if value >= 10 {
        out.push(b'0' + (value / 10) % 10)?;
    }
    out.push(b'0' + value % 10)?;
    Some(())
}

fn sequence(bytes: &[u8]) -> Option<KeyBytes> {
    let mut out = KeyBytes::new();
    out.extend(bytes)?;
    Some(out)
}

#[cfg(test)]
#[path = "encode_ut.rs"]
mod tests;
