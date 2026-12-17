// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Colour text blitter, ANSI SGR/CSI parser, scrolling and cursor for a linear display buffer.
//!
//! The console owns the text cursor and the dirty-row accounting; the caller owns the pixels and
//! performs any cache maintenance for the returned rows. A row index is a pixel row of the
//! screen, so the kernel can clean only the display-buffer bytes it changed.
//!
//! The byte stream is interpreted like a terminal line: printable ASCII is drawn with the active
//! foreground/background colours, CR/LF/BS/TAB move the cursor, and CSI escape sequences update
//! the SGR colour state or move/erase the cursor without drawing their own bytes.

use super::font::{FONT_HEIGHT, FONT_WIDTH, glyph};
use super::pixel::{Color, PixelFormat};

/// Parser state between writes.
const STATE_GROUND: u8 = 0;
const STATE_ESCAPE: u8 = 1;
const STATE_CSI: u8 = 2;

/// Maximum CSI parameters retained for one sequence.
const MAX_PARAMS: usize = 8;

/// A caller-owned linear display buffer.
#[derive(Debug)]
pub struct ScreenBuffer<'a> {
    /// Display-buffer bytes, starting at the top-left pixel.
    pub pixels: &'a mut [u8],
    /// Visible width in pixels.
    pub width: u32,
    /// Visible height in pixels.
    pub height: u32,
    /// Bytes between the start of one row and the next.
    pub pitch: u32,
    /// Pixel encoding.
    pub format: PixelFormat,
}

/// A console or screen failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextError {
    /// The screen is smaller than the console geometry or its stride.
    ScreenTooSmall,
}

/// Inclusive pixel-row range changed by a console operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyRows {
    /// First changed pixel row.
    pub first: u32,
    /// Last changed pixel row, inclusive.
    pub last: u32,
}

impl DirtyRows {
    fn single(row: u32) -> Self {
        Self {
            first: row,
            last: row,
        }
    }

    fn include(&mut self, row: u32) {
        self.first = self.first.min(row);
        self.last = self.last.max(row);
    }
}

/// An 8x16 colour text console over a [`ScreenBuffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextConsole {
    columns: u32,
    rows: u32,
    column: u32,
    row: u32,
    foreground: Color,
    background: Color,
    bold: bool,
    state: u8,
    params: [u16; MAX_PARAMS],
    param_count: usize,
    param_value: u16,
    param_seen: bool,
}

impl TextConsole {
    /// Create a console for `screen`, or fail when it cannot hold one cell.
    pub fn new(screen: &ScreenBuffer<'_>) -> Result<Self, TextError> {
        let columns = screen.width / FONT_WIDTH as u32;
        let rows = screen.height / FONT_HEIGHT as u32;
        if columns == 0 || rows == 0 {
            return Err(TextError::ScreenTooSmall);
        }
        check_screen(screen)?;
        Ok(Self {
            columns,
            rows,
            column: 0,
            row: 0,
            foreground: Color::White,
            background: Color::Black,
            bold: false,
            state: STATE_GROUND,
            params: [0; MAX_PARAMS],
            param_count: 0,
            param_value: 0,
            param_seen: false,
        })
    }

    /// Number of text columns.
    #[must_use]
    pub const fn columns(&self) -> u32 {
        self.columns
    }

    /// Number of text rows.
    #[must_use]
    pub const fn rows(&self) -> u32 {
        self.rows
    }

    /// Current cursor cell `(column, row)`.
    #[must_use]
    pub const fn cursor(&self) -> (u32, u32) {
        (self.column, self.row)
    }

    /// Active foreground colour.
    #[must_use]
    pub const fn foreground(&self) -> Color {
        self.foreground
    }

    /// Active background colour.
    #[must_use]
    pub const fn background(&self) -> Color {
        self.background
    }

    /// Clear the whole screen, reset the cursor, attributes and parser.
    pub fn clear(&mut self, screen: &mut ScreenBuffer<'_>) -> Result<DirtyRows, TextError> {
        check_screen(screen)?;
        let color = screen.format.encode(Color::Black);
        fill(screen, color);
        let dirty = DirtyRows {
            first: 0,
            last: screen.height.saturating_sub(1),
        };
        self.column = 0;
        self.row = 0;
        self.foreground = Color::White;
        self.background = Color::Black;
        self.bold = false;
        self.state = STATE_GROUND;
        self.reset_params();
        draw_cursor(screen, self.column, self.row, cursor_color(self.background));
        Ok(dirty)
    }

    /// Write bytes to the console; returns the pixel rows that changed.
    pub fn write(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        bytes: &[u8],
    ) -> Result<DirtyRows, TextError> {
        check_screen(screen)?;
        if bytes.is_empty() {
            return Ok(DirtyRows::single(self.cursor_row()));
        }
        let mut dirty = self.erase_cursor(screen);
        for &byte in bytes {
            self.feed(screen, byte, &mut dirty);
        }
        draw_cursor(screen, self.column, self.row, cursor_color(self.background));
        dirty.include(self.cursor_row());
        dirty.include(self.cursor_row().saturating_add(FONT_HEIGHT as u32 - 1));
        Ok(dirty)
    }

    fn feed(&mut self, screen: &mut ScreenBuffer<'_>, byte: u8, dirty: &mut DirtyRows) {
        match self.state {
            STATE_GROUND => self.ground(screen, byte, dirty),
            STATE_ESCAPE => {
                self.state = match byte {
                    b'[' => {
                        self.reset_params();
                        STATE_CSI
                    }
                    0x1b => STATE_ESCAPE,
                    _ => STATE_GROUND,
                };
            }
            STATE_CSI => self.csi(screen, byte, dirty),
            _ => self.state = STATE_GROUND,
        }
    }

    fn ground(&mut self, screen: &mut ScreenBuffer<'_>, byte: u8, dirty: &mut DirtyRows) {
        match byte {
            0x1b => self.state = STATE_ESCAPE,
            b'\r' => self.column = 0,
            b'\n' => {
                self.column = 0;
                let row = self.advance_row(screen, dirty);
                dirty.include(row.saturating_mul(FONT_HEIGHT as u32));
            }
            b'\t' => {
                let spaces = 4 - (self.column % 4);
                for _ in 0..spaces {
                    self.put_character(screen, b' ', dirty);
                }
            }
            0x08 => {
                if self.column > 0 {
                    self.column -= 1;
                }
                self.clear_cell(screen, self.column, self.row, dirty);
            }
            0x20..=0x7e => self.put_character(screen, byte, dirty),
            _ => {}
        }
    }

    fn csi(&mut self, screen: &mut ScreenBuffer<'_>, byte: u8, dirty: &mut DirtyRows) {
        match byte {
            b'0'..=b'9' => {
                self.param_value = self
                    .param_value
                    .saturating_mul(10)
                    .saturating_add(u16::from(byte - b'0'));
                self.param_seen = true;
            }
            b';' | b':' => self.push_param(),
            b'?' | b'<' | b'=' | b'>' | 0x20..=0x2f => {}
            b'A' => {
                let count = self.count().max(1);
                self.row = self.row.saturating_sub(count).min(self.last_row());
                self.state = STATE_GROUND;
            }
            b'B' => {
                let count = self.count().max(1);
                self.row = self.row.saturating_add(count).min(self.last_row());
                self.state = STATE_GROUND;
            }
            b'C' => {
                let count = self.count().max(1);
                self.column = self.column.saturating_add(count).min(self.last_column());
                self.state = STATE_GROUND;
            }
            b'D' => {
                let count = self.count().max(1);
                self.column = self.column.saturating_sub(count);
                self.state = STATE_GROUND;
            }
            b'G' => {
                let count = self.count().max(1);
                self.column = count.saturating_sub(1).min(self.last_column());
                self.state = STATE_GROUND;
            }
            b'd' => {
                let count = self.count().max(1);
                self.row = count.saturating_sub(1).min(self.last_row());
                self.state = STATE_GROUND;
            }
            b'H' | b'f' => {
                let row = usize::from(self.param(0)).max(1) - 1;
                let column = usize::from(self.param(1)).max(1) - 1;
                self.row = (row as u32).min(self.last_row());
                self.column = (column as u32).min(self.last_column());
                self.state = STATE_GROUND;
            }
            b'J' => {
                self.erase_display(screen, self.param(0), dirty);
                self.state = STATE_GROUND;
            }
            b'K' => {
                self.erase_line(screen, self.param(0), dirty);
                self.state = STATE_GROUND;
            }
            b'X' => {
                let count = self.count().max(1);
                let end = self.column.saturating_add(count).min(self.columns);
                self.erase_row(screen, self.row, self.column, end, dirty);
                self.state = STATE_GROUND;
            }
            b'm' => {
                self.finish_param();
                self.apply_sgr();
                self.state = STATE_GROUND;
            }
            0x40..=0x7e => self.state = STATE_GROUND,
            0x1b => self.state = STATE_ESCAPE,
            _ => self.state = STATE_GROUND,
        }
    }

    fn reset_params(&mut self) {
        self.params = [0; MAX_PARAMS];
        self.param_count = 0;
        self.param_value = 0;
        self.param_seen = false;
    }

    fn push_param(&mut self) {
        if self.param_count < MAX_PARAMS {
            self.params[self.param_count] = self.param_value;
            self.param_count += 1;
        }
        self.param_value = 0;
        self.param_seen = false;
    }

    fn finish_param(&mut self) {
        if self.param_seen || self.param_count > 0 {
            self.push_param();
        }
    }

    fn param(&self, index: usize) -> u16 {
        self.params.get(index).copied().unwrap_or(0)
    }

    fn count(&self) -> u32 {
        u32::from(self.param(0).max(1))
    }

    fn apply_sgr(&mut self) {
        if self.param_count == 0 {
            self.reset_sgr();
            return;
        }
        let count = self.param_count;
        let params = self.params;
        let mut index = 0usize;
        while index < count {
            let code = params.get(index).copied().unwrap_or(0);
            match code {
                0 => self.reset_sgr(),
                1 => self.bold = true,
                22 => self.bold = false,
                30..=37 => {
                    self.foreground = Color::ansi(code - 30, self.bold);
                }
                39 => self.foreground = Color::White,
                40..=47 => {
                    self.background = Color::ansi(code - 40, false);
                }
                49 => self.background = Color::Black,
                90..=97 => {
                    self.foreground = Color::ansi(code - 90, true);
                }
                100..=107 => {
                    self.background = Color::ansi(code - 100, true);
                }
                38 | 48 => {
                    let Some((color, next)) = extended_color(&params, count, index + 1) else {
                        break;
                    };
                    if code == 38 {
                        self.foreground = color;
                    } else {
                        self.background = color;
                    }
                    index = next;
                    continue;
                }
                _ => {}
            }
            index += 1;
        }
    }

    fn reset_sgr(&mut self) {
        self.foreground = Color::White;
        self.background = Color::Black;
        self.bold = false;
    }

    fn erase_display(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        argument: u16,
        dirty: &mut DirtyRows,
    ) {
        match argument {
            0 => {
                let end = self.columns;
                self.erase_row(screen, self.row, self.column, end, dirty);
                for row in self.row.saturating_add(1)..self.rows {
                    self.erase_row(screen, row, 0, self.columns, dirty);
                }
            }
            1 => {
                for row in 0..self.row {
                    self.erase_row(screen, row, 0, self.columns, dirty);
                }
                self.erase_row(
                    screen,
                    self.row,
                    0,
                    self.column.saturating_add(1).min(self.columns),
                    dirty,
                );
            }
            2 => {
                for row in 0..self.rows {
                    self.erase_row(screen, row, 0, self.columns, dirty);
                }
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, screen: &mut ScreenBuffer<'_>, argument: u16, dirty: &mut DirtyRows) {
        match argument {
            0 => self.erase_row(screen, self.row, self.column, self.columns, dirty),
            1 => self.erase_row(
                screen,
                self.row,
                0,
                self.column.saturating_add(1).min(self.columns),
                dirty,
            ),
            2 => self.erase_row(screen, self.row, 0, self.columns, dirty),
            _ => {}
        }
    }

    fn erase_row(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        row: u32,
        start: u32,
        end: u32,
        dirty: &mut DirtyRows,
    ) {
        if row >= self.rows {
            return;
        }
        let top = row.saturating_mul(FONT_HEIGHT as u32);
        let left = start.min(self.columns).saturating_mul(FONT_WIDTH as u32);
        let right = end.min(self.columns).saturating_mul(FONT_WIDTH as u32);
        let bg = self.background;
        for y in top..top.saturating_add(FONT_HEIGHT as u32) {
            for x in left..right {
                set_pixel(screen, x, y, bg);
            }
        }
        if left < right {
            dirty.include(top);
            dirty.include(top.saturating_add(FONT_HEIGHT as u32 - 1));
        }
    }

    fn put_character(&mut self, screen: &mut ScreenBuffer<'_>, byte: u8, dirty: &mut DirtyRows) {
        self.draw_cell(screen, self.column, self.row, byte, dirty);
        self.column += 1;
        if self.column >= self.columns {
            self.column = 0;
            self.advance_row(screen, dirty);
        }
    }

    fn advance_row(&mut self, screen: &mut ScreenBuffer<'_>, dirty: &mut DirtyRows) -> u32 {
        self.row += 1;
        if self.row >= self.rows {
            self.scroll(screen, dirty);
            self.row = self.rows.saturating_sub(1);
        }
        self.row
    }

    fn scroll(&self, screen: &mut ScreenBuffer<'_>, dirty: &mut DirtyRows) {
        let height = FONT_HEIGHT;
        let pitch = usize::try_from(screen.pitch).unwrap_or(0);
        let rows = usize::try_from(self.rows).unwrap_or(0);
        if height == 0 || pitch == 0 || rows == 0 {
            return;
        }
        let src = height.saturating_mul(pitch);
        let len = rows
            .saturating_sub(1)
            .saturating_mul(height)
            .saturating_mul(pitch);
        if src >= screen.pixels.len() || src.saturating_add(len) > screen.pixels.len() {
            return;
        }
        screen.pixels.copy_within(src..src + len, 0);
        let color = screen.format.encode(self.background);
        let start = rows.saturating_sub(1).saturating_mul(height);
        let y = u32::try_from(start).unwrap_or(screen.height);
        fill_rows(screen, y, screen.height, color);
        dirty.first = 0;
        dirty.last = screen.height.saturating_sub(1);
    }

    fn draw_cell(
        &self,
        screen: &mut ScreenBuffer<'_>,
        column: u32,
        row: u32,
        byte: u8,
        dirty: &mut DirtyRows,
    ) {
        let glyph = glyph(byte);
        let left = column.saturating_mul(FONT_WIDTH as u32);
        let top = row.saturating_mul(FONT_HEIGHT as u32);
        let fg = self.foreground;
        let bg = self.background;
        for (offset, bits) in glyph.data.iter().enumerate() {
            let y = top.saturating_add(u32::try_from(offset).unwrap_or(0));
            for x in 0..FONT_WIDTH {
                let mask = 0x80u8 >> x;
                let color = if *bits & mask != 0 { fg } else { bg };
                set_pixel(
                    screen,
                    left.saturating_add(u32::try_from(x).unwrap_or(0)),
                    y,
                    color,
                );
            }
        }
        dirty.include(top);
        dirty.include(top.saturating_add(FONT_HEIGHT as u32 - 1));
    }

    fn clear_cell(
        &self,
        screen: &mut ScreenBuffer<'_>,
        column: u32,
        row: u32,
        dirty: &mut DirtyRows,
    ) {
        let left = column.saturating_mul(FONT_WIDTH as u32);
        let top = row.saturating_mul(FONT_HEIGHT as u32);
        let bg = self.background;
        for y in top..top.saturating_add(FONT_HEIGHT as u32) {
            for x in left..left.saturating_add(FONT_WIDTH as u32) {
                set_pixel(screen, x, y, bg);
            }
        }
        dirty.include(top);
        dirty.include(top.saturating_add(FONT_HEIGHT as u32 - 1));
    }

    fn erase_cursor(&self, screen: &mut ScreenBuffer<'_>) -> DirtyRows {
        let left = self.column.saturating_mul(FONT_WIDTH as u32);
        let top = self.row.saturating_mul(FONT_HEIGHT as u32);
        let bg = self.background;
        let bottom = top.saturating_add(FONT_HEIGHT as u32);
        let right = left.saturating_add(FONT_WIDTH as u32);
        for y in top..bottom {
            for x in left..left.saturating_add(2) {
                set_pixel(screen, x, y, bg);
            }
        }
        for y in top.saturating_add(FONT_HEIGHT as u32 - 2)..bottom {
            for x in left.saturating_add(2)..right {
                set_pixel(screen, x, y, bg);
            }
        }
        DirtyRows {
            first: top,
            last: bottom.saturating_sub(1),
        }
    }

    fn cursor_row(&self) -> u32 {
        self.row.saturating_mul(FONT_HEIGHT as u32)
    }

    fn last_column(&self) -> u32 {
        self.columns.saturating_sub(1)
    }

    fn last_row(&self) -> u32 {
        self.rows.saturating_sub(1)
    }
}

fn extended_color(
    params: &[u16; MAX_PARAMS],
    count: usize,
    start: usize,
) -> Option<(Color, usize)> {
    let mode = params.get(start).copied()?;
    match mode {
        5 => {
            if start + 1 >= count {
                return None;
            }
            let index = u8::try_from(params.get(start + 1).copied()?).ok()?;
            Some((Color::ansi256(index), start + 2))
        }
        2 => {
            if start + 3 >= count {
                return None;
            }
            let red = u8::try_from(params.get(start + 1).copied()?).ok()?;
            let green = u8::try_from(params.get(start + 2).copied()?).ok()?;
            let blue = u8::try_from(params.get(start + 3).copied()?).ok()?;
            Some((Color::Rgb(red, green, blue), start + 4))
        }
        _ => None,
    }
}

fn cursor_color(background: Color) -> Color {
    if background.red() > 0x80 && background.green() > 0x80 && background.blue() > 0x80 {
        Color::Black
    } else {
        Color::BrightWhite
    }
}

fn draw_cursor(screen: &mut ScreenBuffer<'_>, column: u32, row: u32, color: Color) {
    let left = column.saturating_mul(FONT_WIDTH as u32);
    let top = row.saturating_mul(FONT_HEIGHT as u32);
    let bottom = top.saturating_add(FONT_HEIGHT as u32);
    let right = left.saturating_add(FONT_WIDTH as u32);
    // A full-height left caret plus a bright underline stays visible on every cell and
    // survives the fixed-pitch glyph background.
    for y in top..bottom {
        for x in left..left.saturating_add(2) {
            set_pixel(screen, x, y, color);
        }
    }
    for y in top.saturating_add(FONT_HEIGHT as u32 - 2)..bottom {
        for x in left.saturating_add(2)..right {
            set_pixel(screen, x, y, color);
        }
    }
}

fn check_screen(screen: &ScreenBuffer<'_>) -> Result<(), TextError> {
    let bytes = screen.format.bytes_per_pixel();
    let stride = usize::try_from(screen.width)
        .ok()
        .and_then(|width| width.checked_mul(bytes))
        .ok_or(TextError::ScreenTooSmall)?;
    let pitch = usize::try_from(screen.pitch).map_err(|_| TextError::ScreenTooSmall)?;
    if pitch < stride || !pitch.is_multiple_of(bytes) {
        return Err(TextError::ScreenTooSmall);
    }
    let required = usize::try_from(screen.pitch)
        .ok()
        .and_then(|pitch| pitch.checked_mul(usize::try_from(screen.height).ok()?))
        .ok_or(TextError::ScreenTooSmall)?;
    if required > screen.pixels.len() {
        return Err(TextError::ScreenTooSmall);
    }
    Ok(())
}

fn set_pixel(screen: &mut ScreenBuffer<'_>, x: u32, y: u32, color: Color) {
    if x >= screen.width || y >= screen.height {
        return;
    }
    let bytes = screen.format.bytes_per_pixel();
    let offset = usize::try_from(y)
        .ok()
        .and_then(|row| row.checked_mul(usize::try_from(screen.pitch).ok()?))
        .and_then(|base| {
            usize::try_from(x)
                .ok()
                .and_then(|column| column.checked_mul(bytes))
                .and_then(|column| base.checked_add(column))
        });
    let Some(offset) = offset else {
        return;
    };
    let value = screen.format.encode(color);
    let end = offset.saturating_add(bytes);
    let Some(slot) = screen.pixels.get_mut(offset..end) else {
        return;
    };
    match bytes {
        4 => slot.copy_from_slice(&value.to_le_bytes()),
        2 => slot.copy_from_slice(&(value as u16).to_le_bytes()),
        _ => slot[0] = value as u8,
    }
}

fn fill(screen: &mut ScreenBuffer<'_>, value: u32) {
    fill_rows(screen, 0, screen.height, value);
}

fn fill_rows(screen: &mut ScreenBuffer<'_>, first: u32, last: u32, value: u32) {
    let bytes = screen.format.bytes_per_pixel();
    let pitch = usize::try_from(screen.pitch).unwrap_or(0);
    let top = usize::try_from(first).unwrap_or(0);
    let bottom = usize::try_from(last).unwrap_or(0);
    let start = top.saturating_mul(pitch);
    let end = bottom.saturating_mul(pitch);
    if start >= end || end > screen.pixels.len() {
        return;
    }
    for row in screen.pixels[start..end].chunks_mut(pitch) {
        for pixel in row.chunks_mut(bytes) {
            match bytes {
                4 => pixel.copy_from_slice(&value.to_le_bytes()),
                2 => pixel.copy_from_slice(&(value as u16).to_le_bytes()),
                _ => pixel[0] = value as u8,
            }
        }
    }
}

#[cfg(test)]
#[path = "text_ut.rs"]
mod tests;
