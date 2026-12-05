// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host-testable text model for the userspace `fb:console` provider.
//!
//! The provider consumes the console byte stream that `consd` fans out and keeps a bounded
//! character screen with the VT100 basics the ticket requires: carriage return, line feed,
//! backspace, tab, scrolling, cursor movement and erase in line/display. The model never grows
//! beyond its fixed cell array, so malformed or hostile input cannot exhaust memory or panic.
//!
//! The provider emits the plain console stream through the Pi 4 `DEBUG_WRITE` framebuffer
//! handoff (HDMI1/FB1): `consd` selects the provider as its output sink when it is live, so the
//! same bytes reach HDMI and UART exactly once. When the provider is absent or dies, `consd`
//! returns to its UART sink, whose `DEBUG_WRITE` path the kernel still mirrors to HDMI.
//! Behaviour follows the permissive NetBSD `sys/dev/wscons/wsemul_vt100_subr.c` terminal model
//! (BSD-2-Clause); the implementation is original Rust for the bounded subset.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;

/// Pi 4 HDMI text geometry: 1024x768 at the Raven 8x16 glyph cell.
pub const DEFAULT_COLUMNS: usize = 128;
/// Pi 4 HDMI text geometry: 1024x768 at the Raven 8x16 glyph cell.
pub const DEFAULT_ROWS: usize = 48;
/// Largest accepted screen width.
pub const MAX_COLUMNS: usize = 256;
/// Largest accepted screen height.
pub const MAX_ROWS: usize = 128;
/// Fixed cell storage bound: every accepted geometry fits without allocation.
pub const MAX_CELLS: usize = MAX_COLUMNS * MAX_ROWS;

/// VT100 tab stop width, matching the kernel text console.
const TAB_WIDTH: usize = 4;
/// Largest accepted CSI parameter count (the extra parameters are ignored).
const MAX_PARAMS: usize = 8;
/// Upper bound for one CSI parameter; larger values saturate instead of overflowing.
const MAX_PARAM_VALUE: u16 = 9_999;

/// Screen construction failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenError {
    /// Width or height is zero.
    Empty,
    /// Width exceeds [`MAX_COLUMNS`].
    TooWide,
    /// Height exceeds [`MAX_ROWS`].
    TooTall,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Parser {
    #[default]
    Ground,
    Escape,
    Csi,
}

/// A bounded monochrome character screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextScreen {
    columns: usize,
    rows: usize,
    cells: [u8; MAX_CELLS],
    column: usize,
    row: usize,
    parser: Parser,
    params: [u16; MAX_PARAMS],
    param_count: usize,
    param_value: u16,
    param_seen: bool,
}

impl TextScreen {
    /// Create the default Pi 4 text screen (128x48 cells).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            columns: DEFAULT_COLUMNS,
            rows: DEFAULT_ROWS,
            cells: [b' '; MAX_CELLS],
            column: 0,
            row: 0,
            parser: Parser::Ground,
            params: [0; MAX_PARAMS],
            param_count: 0,
            param_value: 0,
            param_seen: false,
        }
    }

    /// Create a screen with an explicit geometry.
    ///
    /// # Errors
    ///
    /// Returns [`ScreenError::Empty`] for a zero dimension, or the dimension-specific bound
    /// error when the geometry exceeds the fixed storage.
    pub fn with_geometry(columns: usize, rows: usize) -> Result<Self, ScreenError> {
        if columns == 0 || rows == 0 {
            return Err(ScreenError::Empty);
        }
        if columns > MAX_COLUMNS {
            return Err(ScreenError::TooWide);
        }
        if rows > MAX_ROWS {
            return Err(ScreenError::TooTall);
        }
        let mut screen = Self::new();
        screen.columns = columns;
        screen.rows = rows;
        screen.clear();
        Ok(screen)
    }

    /// Number of text columns.
    #[must_use]
    pub const fn columns(&self) -> usize {
        self.columns
    }

    /// Number of text rows.
    #[must_use]
    pub const fn rows(&self) -> usize {
        self.rows
    }

    /// Current cursor cell `(column, row)`.
    #[must_use]
    pub const fn cursor(&self) -> (usize, usize) {
        (self.column, self.row)
    }

    /// One cell, or `None` when the position is outside the active screen.
    #[must_use]
    pub fn cell(&self, column: usize, row: usize) -> Option<u8> {
        self.index(column, row).map(|index| self.cells[index])
    }

    /// One full row without the trailing padding, or `None` when the row is outside the screen.
    #[must_use]
    pub fn line(&self, row: usize) -> Option<&[u8]> {
        if row >= self.rows {
            return None;
        }
        let end = self.columns.saturating_mul(row.saturating_add(1));
        let start = self.columns.saturating_mul(row);
        let line = self.cells.get(start..end)?;
        let length = line
            .iter()
            .rposition(|cell| *cell != b' ')
            .map_or(0, |last| last + 1);
        line.get(..length)
    }

    /// Clear the active screen and reset the cursor and parser.
    pub fn clear(&mut self) {
        let end = self.columns.saturating_mul(self.rows).min(MAX_CELLS);
        for cell in &mut self.cells[..end] {
            *cell = b' ';
        }
        self.column = 0;
        self.row = 0;
        self.reset_parser();
    }

    /// Apply console bytes and return the bytes a plain line console may print.
    ///
    /// Printable bytes and the CR/LF/BS/TAB controls are copied to `emit` unchanged; escape
    /// sequences update the screen model but are not emitted. The returned count is the number
    /// of input bytes consumed.
    pub fn apply(&mut self, bytes: &[u8], emit: &mut Vec<u8>) -> usize {
        for &byte in bytes {
            self.feed(byte, emit);
        }
        bytes.len()
    }

    fn feed(&mut self, byte: u8, emit: &mut Vec<u8>) {
        match self.parser {
            Parser::Ground => self.ground(byte, emit),
            Parser::Escape => {
                self.parser = match byte {
                    b'[' => {
                        self.reset_params();
                        Parser::Csi
                    }
                    0x1b => Parser::Escape,
                    _ => Parser::Ground,
                };
            }
            Parser::Csi => self.csi(byte),
        }
    }

    fn ground(&mut self, byte: u8, emit: &mut Vec<u8>) {
        match byte {
            0x07 => {}
            0x08 => {
                if self.column > 0 {
                    self.column -= 1;
                    let (column, row) = (self.column, self.row);
                    self.set(column, row, b' ');
                    emit.push(0x08);
                }
            }
            0x09 => {
                let spaces = TAB_WIDTH - (self.column % TAB_WIDTH);
                for _ in 0..spaces {
                    self.put(b' ');
                    emit.push(b' ');
                }
            }
            0x0a => {
                self.newline();
                emit.push(0x0a);
            }
            0x0d => {
                self.column = 0;
                emit.push(0x0d);
            }
            0x1b => self.parser = Parser::Escape,
            0x20..=0x7e => {
                self.put(byte);
                emit.push(byte);
            }
            _ => {}
        }
    }

    fn csi(&mut self, byte: u8) {
        match byte {
            b'0'..=b'9' => {
                let digit = u16::from(byte - b'0');
                self.param_value = self
                    .param_value
                    .saturating_mul(10)
                    .saturating_add(digit)
                    .min(MAX_PARAM_VALUE);
                self.param_seen = true;
            }
            b';' => self.push_param(),
            b'?' | b'<' | b'=' | b'>' => {}
            0x20..=0x2f => {}
            0x40..=0x7e => {
                if self.param_seen || self.param_count > 0 {
                    self.push_param();
                }
                self.dispatch(byte);
                self.parser = Parser::Ground;
            }
            0x1b => {
                self.parser = Parser::Escape;
            }
            _ => self.parser = Parser::Ground,
        }
    }

    fn dispatch(&mut self, final_byte: u8) {
        match final_byte {
            b'A' => {
                let count = self.count();
                self.row = self.row.saturating_sub(count);
            }
            b'B' => {
                let count = self.count();
                self.row = self.row.saturating_add(count).min(self.last_row());
            }
            b'C' => {
                let count = self.count();
                self.column = self.column.saturating_add(count).min(self.last_column());
            }
            b'D' => {
                let count = self.count();
                self.column = self.column.saturating_sub(count);
            }
            b'G' => {
                let count = self.count();
                self.column = count.saturating_sub(1).min(self.last_column());
            }
            b'd' => {
                let count = self.count();
                self.row = count.saturating_sub(1).min(self.last_row());
            }
            b'H' | b'f' => {
                let row = usize::from(self.param(0)).saturating_sub(1);
                let column = usize::from(self.param(1)).saturating_sub(1);
                self.row = row.min(self.last_row());
                self.column = column.min(self.last_column());
            }
            b'J' => self.erase_display(self.param(0)),
            b'K' => self.erase_line(self.param(0)),
            b'X' => {
                let count = self.count();
                let end = self.column.saturating_add(count).min(self.columns);
                self.erase_row(self.row, self.column, end);
            }
            b'S' => self.scroll_up(self.count()),
            b'T' => self.scroll_down(self.count()),
            _ => {}
        }
    }

    fn put(&mut self, byte: u8) {
        if self.column >= self.columns || self.row >= self.rows {
            self.newline();
        }
        let (column, row) = (self.column, self.row);
        self.set(column, row, byte);
        self.column = self.column.saturating_add(1);
        if self.column >= self.columns {
            self.column = 0;
            self.newline();
        }
    }

    fn newline(&mut self) {
        self.column = 0;
        if self.row.saturating_add(1) >= self.rows {
            self.scroll_up(1);
            self.row = self.last_row();
        } else {
            self.row = self.row.saturating_add(1);
        }
    }

    fn scroll_up(&mut self, count: usize) {
        let count = count.min(self.rows);
        if count == 0 {
            return;
        }
        let width = self.columns;
        let height = self.rows;
        let moved = height.saturating_sub(count);
        if moved > 0 {
            let source = width.saturating_mul(count);
            let length = width.saturating_mul(moved);
            if source.saturating_add(length) <= MAX_CELLS {
                self.cells.copy_within(source..source + length, 0);
            }
        }
        let start = width.saturating_mul(moved);
        let end = width.saturating_mul(height).min(MAX_CELLS);
        for cell in &mut self.cells[start..end] {
            *cell = b' ';
        }
    }

    fn scroll_down(&mut self, count: usize) {
        let count = count.min(self.rows);
        if count == 0 {
            return;
        }
        let width = self.columns;
        let height = self.rows;
        let moved = height.saturating_sub(count);
        if moved > 0 {
            let destination = width.saturating_mul(count);
            let length = width.saturating_mul(moved);
            if destination.saturating_add(length) <= MAX_CELLS {
                self.cells.copy_within(0..length, destination);
            }
        }
        let end = width.saturating_mul(count).min(MAX_CELLS);
        for cell in &mut self.cells[..end] {
            *cell = b' ';
        }
    }

    fn erase_display(&mut self, argument: u16) {
        match argument {
            0 => {
                let end = self.columns;
                self.erase_row(self.row, self.column, end);
                for row in self.row.saturating_add(1)..self.rows {
                    self.erase_row(row, 0, self.columns);
                }
            }
            1 => {
                for row in 0..self.row {
                    self.erase_row(row, 0, self.columns);
                }
                self.erase_row(self.row, 0, self.column.saturating_add(1));
            }
            2 => {
                for row in 0..self.rows {
                    self.erase_row(row, 0, self.columns);
                }
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, argument: u16) {
        match argument {
            0 => self.erase_row(self.row, self.column, self.columns),
            1 => self.erase_row(self.row, 0, self.column.saturating_add(1)),
            2 => self.erase_row(self.row, 0, self.columns),
            _ => {}
        }
    }

    fn erase_row(&mut self, row: usize, start: usize, end: usize) {
        if row >= self.rows {
            return;
        }
        let start = start.min(self.columns);
        let end = end.min(self.columns);
        for column in start..end {
            self.set(column, row, b' ');
        }
    }

    fn set(&mut self, column: usize, row: usize, byte: u8) {
        if let Some(index) = self.index(column, row)
            && let Some(cell) = self.cells.get_mut(index)
        {
            *cell = byte;
        }
    }

    fn index(&self, column: usize, row: usize) -> Option<usize> {
        if column >= self.columns || row >= self.rows {
            return None;
        }
        let index = row.checked_mul(self.columns)?.checked_add(column)?;
        (index < MAX_CELLS).then_some(index)
    }

    fn last_row(&self) -> usize {
        self.rows.saturating_sub(1)
    }

    fn last_column(&self) -> usize {
        self.columns.saturating_sub(1)
    }

    fn reset_parser(&mut self) {
        self.parser = Parser::Ground;
        self.reset_params();
    }

    fn reset_params(&mut self) {
        self.params = [0; MAX_PARAMS];
        self.param_count = 0;
        self.param_value = 0;
        self.param_seen = false;
    }

    fn push_param(&mut self) {
        if self.param_count < MAX_PARAMS {
            if let Some(slot) = self.params.get_mut(self.param_count) {
                *slot = self.param_value;
            }
            self.param_count = self.param_count.saturating_add(1);
        }
        self.param_value = 0;
        self.param_seen = false;
    }

    fn param(&self, index: usize) -> u16 {
        self.params.get(index).copied().unwrap_or(0)
    }

    /// A cursor/scroll count: a missing or zero VT100 argument means one.
    fn count(&self) -> usize {
        let first = self.param(0);
        usize::from(if first == 0 { 1 } else { first })
    }
}

impl Default for TextScreen {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
