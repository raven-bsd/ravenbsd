// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Terminal input modes and the output-side mode tracker.
//!
//! Physical consoles split terminal emulation from key encoding: applications select cursor-key
//! and keypad modes with bytes written to the terminal, while the keyboard encoder must see that
//! state before producing the next key sequence. This module supplies the shared mode bits and a
//! byte-oriented parser for `DECCKM` (`CSI ? 1 h/l`), `DECKPAM`/`DECKPNM` (`ESC =/>`) and `RIS`
//! (`ESC c`). It follows the VT100/teken/wsemul_vt100 state boundaries and never allocates.

/// Terminal input modes that change keyboard encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalModes {
    /// `DECCKM`: cursor keys send `ESC O A` instead of `ESC [ A`.
    pub application_cursor: bool,
    /// `DECKPAM`: numeric keypad sends `ESC O p`-style sequences.
    pub application_keypad: bool,
}

impl TerminalModes {
    /// Normal cursor and numeric keypad mode.
    pub const NORMAL: Self = Self {
        application_cursor: false,
        application_keypad: false,
    };

    /// Encode the mode bits for the `kbd:modes` console state file.
    #[must_use]
    pub const fn encode(self) -> u8 {
        (self.application_cursor as u8) | ((self.application_keypad as u8) << 1)
    }

    /// Decode the low two mode bits from the console state file.
    #[must_use]
    pub const fn decode(byte: u8) -> Self {
        Self {
            application_cursor: byte & 1 != 0,
            application_keypad: byte & 2 != 0,
        }
    }

    /// Strictly decode one wire byte, rejecting undocumented bits.
    #[must_use]
    pub const fn from_wire(byte: u8) -> Option<Self> {
        if byte & !0b11 != 0 {
            None
        } else {
            Some(Self::decode(byte))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    String,
    StringEscape,
}

/// Incremental parser for output bytes that select terminal input modes.
///
/// Feed every byte written to the console sink; writes may split an escape sequence at any point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalModeParser {
    state: State,
    modes: TerminalModes,
    string_is_osc: bool,
    csi_first: bool,
    csi_private: bool,
    csi_invalid: bool,
    csi_param: u16,
    csi_saw_one: bool,
}

impl TerminalModeParser {
    /// A parser at ground state with normal cursor and keypad modes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: State::Ground,
            modes: TerminalModes::NORMAL,
            string_is_osc: false,
            csi_first: false,
            csi_private: false,
            csi_invalid: false,
            csi_param: 0,
            csi_saw_one: false,
        }
    }

    /// Current decoded terminal input modes.
    #[must_use]
    pub const fn modes(&self) -> TerminalModes {
        self.modes
    }

    /// Feed output bytes; returns true when the decoded modes changed.
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        let before = self.modes;
        for &byte in bytes {
            self.step(byte);
        }
        self.modes != before
    }

    fn reset(&mut self) {
        self.state = State::Ground;
        self.modes = TerminalModes::NORMAL;
        self.string_is_osc = false;
        self.reset_csi();
    }

    fn reset_csi(&mut self) {
        self.csi_first = false;
        self.csi_private = false;
        self.csi_invalid = false;
        self.csi_param = 0;
        self.csi_saw_one = false;
    }

    fn begin_csi(&mut self) {
        self.state = State::Csi;
        self.reset_csi();
        self.csi_first = true;
    }

    fn step(&mut self, byte: u8) {
        match self.state {
            State::Ground => {
                if byte == 0x1b {
                    self.state = State::Escape;
                }
            }
            State::Escape => match byte {
                0x1b => self.state = State::Escape,
                b'[' => self.begin_csi(),
                b']' => {
                    self.state = State::String;
                    self.string_is_osc = true;
                }
                b'P' | b'X' | b'^' | b'_' => {
                    self.state = State::String;
                    self.string_is_osc = false;
                }
                b'=' => {
                    self.modes.application_keypad = true;
                    self.state = State::Ground;
                }
                b'>' => {
                    self.modes.application_keypad = false;
                    self.state = State::Ground;
                }
                b'c' => self.reset(),
                0x20..=0x2f => self.state = State::EscapeIntermediate,
                _ => self.state = State::Ground,
            },
            State::EscapeIntermediate => match byte {
                0x1b => self.state = State::Escape,
                0x20..=0x2f => {}
                0x30..=0x7e => self.state = State::Ground,
                _ => self.state = State::Ground,
            },
            State::String => match byte {
                0x1b => self.state = State::StringEscape,
                0x07 if self.string_is_osc => self.state = State::Ground,
                _ => {}
            },
            State::StringEscape => match byte {
                b'\\' => {
                    self.state = State::Ground;
                    self.string_is_osc = false;
                }
                0x1b => {}
                _ => self.state = State::String,
            },
            State::Csi => self.step_csi(byte),
        }
    }

    fn step_csi(&mut self, byte: u8) {
        if self.csi_first {
            self.csi_first = false;
            match byte {
                b'?' => {
                    self.csi_private = true;
                    return;
                }
                b'<' | b'=' | b'>' => {
                    self.csi_invalid = true;
                    return;
                }
                _ => {}
            }
        }
        match byte {
            0x1b => {
                self.state = State::Escape;
                self.reset_csi();
            }
            0x40..=0x7e => {
                if self.csi_param == 1 {
                    self.csi_saw_one = true;
                }
                if self.csi_private
                    && !self.csi_invalid
                    && self.csi_saw_one
                    && matches!(byte, b'h' | b'l')
                {
                    self.modes.application_cursor = byte == b'h';
                }
                self.state = State::Ground;
                self.reset_csi();
            }
            b'0'..=b'9' => {
                self.csi_param = self
                    .csi_param
                    .saturating_mul(10)
                    .saturating_add(u16::from(byte - b'0'));
            }
            b';' => {
                if self.csi_param == 1 {
                    self.csi_saw_one = true;
                }
                self.csi_param = 0;
            }
            _ => self.csi_invalid = true,
        }
    }
}

#[cfg(test)]
#[path = "modes_ut.rs"]
mod tests;
