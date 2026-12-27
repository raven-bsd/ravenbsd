// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! HID usage-to-character maps for the US and UK keyboard layouts, with modifiers and locks.

/// First HID usage identifier of the left/right modifier byte (Left Control).
pub const MODIFIER_FIRST: u8 = 0xe0;
/// Last HID usage identifier of the modifier byte (Right GUI).
pub const MODIFIER_LAST: u8 = 0xe7;
/// HID usage identifier of Caps Lock.
pub const CAPS_LOCK: u8 = 0x39;
/// HID usage identifier of Scroll Lock.
pub const SCROLL_LOCK: u8 = 0x47;
/// HID usage identifier of Num Lock.
pub const NUM_LOCK: u8 = 0x53;

/// Left Control modifier bit.
pub const LEFT_CTRL: u8 = 1 << 0;
/// Left Shift modifier bit.
pub const LEFT_SHIFT: u8 = 1 << 1;
/// Left Alt modifier bit.
pub const LEFT_ALT: u8 = 1 << 2;
/// Left GUI modifier bit.
pub const LEFT_GUI: u8 = 1 << 3;
/// Right Control modifier bit.
pub const RIGHT_CTRL: u8 = 1 << 4;
/// Right Shift modifier bit.
pub const RIGHT_SHIFT: u8 = 1 << 5;
/// Right Alt / AltGr modifier bit.
pub const RIGHT_ALT: u8 = 1 << 6;
/// Right GUI modifier bit.
pub const RIGHT_GUI: u8 = 1 << 7;

/// A supported keyboard layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// US English.
    #[default]
    Us,
    /// UK English.
    Uk,
}

impl Layout {
    /// The layout label used by the `dtrace`/driver output and tests.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Us => "us",
            Self::Uk => "uk",
        }
    }
}

/// True when `usage` is a keyboard modifier bit.
#[must_use]
pub const fn is_modifier(usage: u8) -> bool {
    usage >= MODIFIER_FIRST && usage <= MODIFIER_LAST
}

/// True when either Shift bit is held.
#[must_use]
pub const fn shift(modifiers: u8) -> bool {
    modifiers & (LEFT_SHIFT | RIGHT_SHIFT) != 0
}

/// True when either Control bit is held.
#[must_use]
pub const fn control(modifiers: u8) -> bool {
    modifiers & (LEFT_CTRL | RIGHT_CTRL) != 0
}

/// True when Left Alt is held.
#[must_use]
pub const fn alt(modifiers: u8) -> bool {
    modifiers & LEFT_ALT != 0
}

/// True when Right Alt (AltGr) is held.
#[must_use]
pub const fn altgr(modifiers: u8) -> bool {
    modifiers & RIGHT_ALT != 0
}

/// True when either GUI bit is held.
#[must_use]
pub const fn gui(modifiers: u8) -> bool {
    modifiers & (LEFT_GUI | RIGHT_GUI) != 0
}

/// Translate one HID keyboard usage to ASCII for the US layout.
///
/// This is the S60-compatible entry point; the full layout/modifier entry point is
/// [`key_to_ascii_layout`]. Non-ASCII level-3 characters require [`encode_usage`] and its UTF-8
/// byte output.
#[must_use]
pub fn key_to_ascii(usage: u8, shift: bool, caps: bool) -> Option<u8> {
    let modifiers = if shift { LEFT_SHIFT } else { 0 };
    key_to_ascii_layout(usage, Layout::Us, modifiers, caps, false)
}

/// Translate one HID keyboard usage with a layout, modifiers and locks.
///
/// Left Alt suppresses this single-byte compatibility helper; [`encode_usage`] handles Meta as
/// an ESC prefix. Right Alt is AltGr and, for US/UK, its level-3 characters are non-ASCII or
/// dead keys and therefore return `None` in this byte view. Control applies the standard ASCII
/// control mapping after the base/shift selected by the layout and Caps Lock. Num Lock selects
/// digits for the keypad; without it the keypad digits are navigation keys with no ASCII.
#[must_use]
pub fn key_to_ascii_layout(
    usage: u8,
    layout: Layout,
    modifiers: u8,
    caps: bool,
    num_lock: bool,
) -> Option<u8> {
    if altgr(modifiers) {
        return level3(layout, usage);
    }
    if alt(modifiers) {
        return None;
    }
    let character = char_for_usage(layout, usage, modifiers, caps, num_lock)?;
    if !character.is_ascii() {
        return None;
    }
    u8::try_from(u32::from(character)).ok()
}

/// Translate one HID keyboard usage to a character without Meta/AltGr suppression.
///
/// The encoder handles Left Alt as an ESC prefix and AltGr separately; this helper maps the
/// base/shift/Caps/Num-Lock character and standard Control bytes, including UTF-8 characters
/// such as the UK `£` on Shift+3.
#[must_use]
pub(crate) fn char_for_usage(
    layout: Layout,
    usage: u8,
    modifiers: u8,
    caps: bool,
    num_lock: bool,
) -> Option<char> {
    let character = if (0x54..=0x63).contains(&usage) || usage == 0x67 {
        keypad(usage, num_lock)?
    } else if (0x04..=0x1d).contains(&usage) {
        let letter = base(layout, usage)?;
        if shift(modifiers) ^ caps {
            letter.to_ascii_uppercase()
        } else {
            letter
        }
    } else {
        let base = base(layout, usage)?;
        if shift(modifiers) {
            shifted(layout, usage, base)
        } else {
            base
        }
    };
    if control(modifiers) {
        return control_character(character);
    }
    Some(character)
}

/// Level-3 (AltGr) characters for US/UK. The ISO level-3 characters are non-ASCII (€, é, ...);
/// the byte console queue cannot represent them, so no US/UK AltGr combination yields a byte.
fn level3(_layout: Layout, _usage: u8) -> Option<u8> {
    None
}

/// Base (unshifted) usage map.
fn base(layout: Layout, usage: u8) -> Option<char> {
    let character = match usage {
        0x04..=0x1d => char::from(b'a' + (usage - 0x04)),
        0x1e..=0x26 => char::from(b'1' + (usage - 0x1e)),
        0x27 => '0',
        0x28 => '\r',
        0x29 => '\x1b',
        0x2a => '\x7f',
        0x2b => '\t',
        0x2c => ' ',
        0x2d => '-',
        0x2e => '=',
        0x2f => '[',
        0x30 => ']',
        0x31 if layout == Layout::Uk => '#',
        0x31 => '\\',
        0x32 => '#',
        0x33 => ';',
        0x34 => '\'',
        0x35 => '`',
        0x36 => ',',
        0x37 => '.',
        0x38 => '/',
        0x64 => '\\',
        _ => return None,
    };
    Some(character)
}

/// Shifted usage map, with the layout-specific ISO keys.
fn shifted(layout: Layout, usage: u8, base: char) -> char {
    match (layout, usage) {
        (Layout::Uk, 0x1f) => '"',
        (Layout::Uk, 0x20) => '£',
        (Layout::Uk, 0x34) => '@',
        (Layout::Uk, 0x35) => '`',
        (Layout::Uk, 0x31) => '~',
        (Layout::Uk, 0x32) => '~',
        (Layout::Uk, 0x64) => '|',
        (Layout::Us, 0x31) => '|',
        (Layout::Us, 0x32) => '~',
        (Layout::Us, 0x64) => '|',
        (_, 0x1e) => '!',
        (_, 0x1f) => '@',
        (_, 0x20) => '#',
        (_, 0x21) => '$',
        (_, 0x22) => '%',
        (_, 0x23) => '^',
        (_, 0x24) => '&',
        (_, 0x25) => '*',
        (_, 0x26) => '(',
        (_, 0x27) => ')',
        (_, 0x2d) => '_',
        (_, 0x2e) => '+',
        (_, 0x2f) => '{',
        (_, 0x30) => '}',
        (_, 0x33) => ':',
        (_, 0x34) => '"',
        (_, 0x35) => '~',
        (_, 0x36) => '<',
        (_, 0x37) => '>',
        (_, 0x38) => '?',
        _ => base,
    }
}

/// Keypad usages in numeric mode.
fn keypad(usage: u8, num_lock: bool) -> Option<char> {
    match usage {
        0x54 => Some('/'),
        0x55 => Some('*'),
        0x56 => Some('-'),
        0x57 => Some('+'),
        0x58 => Some('\r'),
        0x59 if num_lock => Some('1'),
        0x5a if num_lock => Some('2'),
        0x5b if num_lock => Some('3'),
        0x5c if num_lock => Some('4'),
        0x5d if num_lock => Some('5'),
        0x5e if num_lock => Some('6'),
        0x5f if num_lock => Some('7'),
        0x60 if num_lock => Some('8'),
        0x61 if num_lock => Some('9'),
        0x62 if num_lock => Some('0'),
        0x63 if num_lock => Some('.'),
        0x67 => Some('='),
        _ => None,
    }
}

/// Standard ASCII control mapping.
fn control_character(character: char) -> Option<char> {
    if !character.is_ascii() {
        return Some(character);
    }
    if character.is_ascii_alphabetic() {
        return char::from_u32(
            u32::from(character.to_ascii_lowercase())
                .wrapping_sub(u32::from('a'))
                .wrapping_add(1),
        );
    }
    let mapped = match character {
        '[' | '{' => '\x1b',
        '\\' | '|' => '\x1c',
        ']' | '}' => '\x1d',
        '^' | '6' => '\x1e',
        '_' | '-' => '\x1f',
        '@' | '2' | ' ' => '\0',
        '?' => '\x7f',
        other => other,
    };
    Some(mapped)
}

#[cfg(test)]
#[path = "keymap_ut.rs"]
mod tests;
