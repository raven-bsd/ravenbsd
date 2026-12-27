// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Colour text blitter, ANSI SGR/CSI parser, scrolling and cursor for a linear display buffer.
//!
//! The console owns the text cursor and the dirty-row accounting; the caller owns the pixels and
//! performs any cache maintenance for the returned rows. A row index is a pixel row of the
//! screen, so the kernel can clean only the display-buffer bytes it changed.
//!
//! The byte stream is interpreted like a terminal line: UTF-8 is drawn with the active
//! foreground/background colours, CR/LF/BS/TAB move the cursor, and CSI escape sequences update
//! the SGR colour state or move/erase the cursor without drawing their own bytes. The parser and
//! the cursor follow the NetBSD `wsemul_vt100` and `rasops` behaviour: every CSI sequence
//! finalises its last parameter before dispatch, a full row uses delayed wrap, backspace moves
//! without erasing, and the cursor reverses the cell pixels so removing it restores the glyph.
//!
//! Scroll regions, line/character insertion and deletion, tab stops, origin/insert modes and
//! their CSI aliases follow the permissive FreeBSD `sys/teken/teken_subr.h` and NetBSD
//! `sys/dev/wscons/wsemul_vt100_subr.c` models (BSD-2-Clause/BSD-3-Clause). The pixel and cache
//! integration remains native to this renderer.

extern crate alloc;

use super::font::{ConsoleFont, FONT_HEIGHT, default_font};
use super::pixel::{Color, PixelFormat};
use alloc::{collections::TryReserveError, vec::Vec};

/// Parser state between writes.
const STATE_GROUND: u8 = 0;
const STATE_ESCAPE: u8 = 1;
const STATE_CSI: u8 = 2;
const STATE_STRING: u8 = 3;
const STATE_STRING_ESCAPE: u8 = 4;
const STATE_CHARSET: u8 = 5;

/// Maximum CSI parameters retained for one sequence.
const MAX_PARAMS: usize = 16;

/// Number of text rows whose blank state is tracked for cheap erase skipping.
const MAX_TRACKED_ROWS: usize = 512;
/// Number of `u64` words in the per-row ink bitmap.
const INK_WORDS: usize = MAX_TRACKED_ROWS / 64;

/// Default tab stop interval in columns.
const TAB_INTERVAL: u32 = 8;
/// Maximum columns represented by the tab-stop bitmap.
const TAB_COLUMNS: usize = 512;
/// Number of `u64` words in the tab-stop bitmap.
const TAB_WORDS: usize = TAB_COLUMNS / 64;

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
    /// No pixel rows changed.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.first > self.last
    }

    fn include(&mut self, row: u32) {
        self.first = self.first.min(row);
        self.last = self.last.max(row);
    }

    fn include_range(&mut self, first: u32, last: u32) {
        self.include(first);
        self.include(last);
    }
}

/// Damage accumulated in text-row bands, allowing disjoint updates to be
/// snapshotted without copying the untouched rows between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowDamage {
    bounds: DirtyRows,
    bands: [u64; INK_WORDS],
    band_height: u32,
}

impl RowDamage {
    /// No damage in a screen of `height` pixel rows for the default 16-pixel cell.
    pub const fn empty(height: u32) -> Self {
        Self::empty_for(height, FONT_HEIGHT as u32)
    }

    /// No damage in a screen of `height` pixel rows for a cell of `band_height` pixels.
    pub const fn empty_for(height: u32, band_height: u32) -> Self {
        Self {
            bounds: DirtyRows {
                first: height,
                last: 0,
            },
            bands: [0; INK_WORDS],
            band_height,
        }
    }

    /// Invalidate the entire screen.
    pub fn all(height: u32) -> Self {
        Self::all_for(height, FONT_HEIGHT as u32)
    }

    /// Invalidate the entire screen for a cell of `band_height` pixels.
    pub fn all_for(height: u32, band_height: u32) -> Self {
        let mut damage = Self::empty_for(height, band_height);
        if height != 0 {
            damage.include_range(0, height - 1);
        }
        damage
    }

    /// A bounding range for the early presenter and existing text clients.
    pub const fn bounds(self) -> DirtyRows {
        self.bounds
    }

    /// Accumulate another ordered terminal write.
    pub fn merge(&mut self, other: Self) {
        if !other.bounds.is_empty() {
            self.bounds
                .include_range(other.bounds.first, other.bounds.last);
            for (here, incoming) in self.bands.iter_mut().zip(other.bands) {
                *here |= incoming;
            }
        }
    }

    /// Iterate over adjacent changed text rows, skipping untouched bands.
    pub fn ranges(&self) -> impl Iterator<Item = DirtyRows> + '_ {
        let step = self.band_height.max(1);
        let mut row = self.bounds.first / step;
        let last = self.bounds.last / step;
        let covered = |row: u32| {
            let row = row as usize;
            self.bands
                .get(row / 64)
                .is_none_or(|word| word & (1 << (row % 64)) != 0)
        };
        core::iter::from_fn(move || {
            if self.bounds.is_empty() {
                return None;
            }
            // Untracked geometry is uncommon; even there, never lose damage.
            if last as usize >= MAX_TRACKED_ROWS {
                let result = (row <= last).then_some(self.bounds);
                row = last + 1;
                return result;
            }
            while row <= last && !covered(row) {
                row += 1;
            }
            if row > last {
                return None;
            }
            let first = row * step;
            row += 1;
            while row <= last && covered(row) {
                row += 1;
            }
            Some(DirtyRows {
                first: first.max(self.bounds.first),
                last: (row * step - 1).min(self.bounds.last),
            })
        })
    }

    fn include_range(&mut self, first: u32, last: u32) {
        self.bounds.include_range(first, last);
        let step = self.band_height.max(1);
        let end = (last / step).min(MAX_TRACKED_ROWS as u32 - 1);
        for row in first / step..=end {
            let row = row as usize;
            self.bands[row / 64] |= 1 << (row % 64);
        }
    }
}

/// A colour text console over a [`ScreenBuffer`] with a chosen bitmap font.
#[derive(Debug, PartialEq, Eq)]
pub struct TextConsole {
    font: &'static ConsoleFont,
    columns: u32,
    rows: u32,
    column: u32,
    row: u32,
    foreground: Color,
    background: Color,
    bold: bool,
    reverse: bool,
    underline: bool,
    cursor_visible: bool,
    cursor_drawn: bool,
    autowrap: bool,
    application_cursor: bool,
    application_keypad: bool,
    origin_mode: bool,
    insert_mode: bool,
    scroll_top: u32,
    scroll_bottom: u32,
    tab_stops: [u64; TAB_WORDS],
    pending_wrap: bool,
    synchronized: bool,
    synchronized_bytes: usize,
    state: u8,
    private_mode: bool,
    params: [u16; MAX_PARAMS],
    param_count: usize,
    param_value: u16,
    param_seen: bool,
    saved_column: u32,
    saved_row: u32,
    saved_foreground: Color,
    saved_background: Color,
    saved_bold: bool,
    saved_reverse: bool,
    saved_underline: bool,
    saved_valid: bool,
    ink_rows: [u64; INK_WORDS],
    utf8: [u8; 4],
    utf8_len: usize,
    utf8_expected: usize,
    cells: Vec<Option<PaintCell>>,
    primary_pixels: Vec<u8>,
    primary: Option<PrimaryState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PaintCell {
    character: char,
    foreground: u32,
    background: u32,
    bold: bool,
    underline: bool,
}

/// Runtime storage for character/attribute comparisons and primary-screen preservation.
pub struct CellStorage {
    cells: Vec<Option<PaintCell>>,
    primary_pixels: Vec<u8>,
}

impl CellStorage {
    /// Reserve storage for a screen using the default native 8x16 font.
    pub fn allocate(width: u32, height: u32, pixel_bytes: usize) -> Result<Self, TryReserveError> {
        Self::allocate_with_font(default_font(), width, height, pixel_bytes)
    }

    /// Reserve storage for a screen using the cells of `font`.
    pub fn allocate_with_font(
        font: &ConsoleFont,
        width: u32,
        height: u32,
        pixel_bytes: usize,
    ) -> Result<Self, TryReserveError> {
        let cells = width as usize / font.width() * (height as usize / font.height());
        let mut storage = Self {
            cells: Vec::new(),
            primary_pixels: Vec::new(),
        };
        storage.cells.try_reserve_exact(cells)?;
        storage.primary_pixels.try_reserve_exact(pixel_bytes)?;
        storage.cells.resize(cells, None);
        storage.primary_pixels.resize(pixel_bytes, 0);
        Ok(storage)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PrimaryState {
    column: u32,
    row: u32,
    foreground: Color,
    background: Color,
    bold: bool,
    reverse: bool,
    underline: bool,
    cursor_visible: bool,
    autowrap: bool,
    pending_wrap: bool,
    saved: SavedCursor,
    ink_rows: [u64; INK_WORDS],
    scroll_top: u32,
    scroll_bottom: u32,
    origin_mode: bool,
    insert_mode: bool,
    tab_stops: [u64; TAB_WORDS],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SavedCursor {
    position: (u32, u32),
    attributes: Option<(Color, Color, bool, bool, bool)>,
}

impl TextConsole {
    /// Create a console using the default native 8x16 Terminus font.
    pub fn new(screen: &ScreenBuffer<'_>) -> Result<Self, TextError> {
        Self::with_font(screen, default_font())
    }

    /// Create a console using the exact font selected by a [`super::present::ConsoleLayout`].
    pub fn with_font(
        screen: &ScreenBuffer<'_>,
        font: &'static ConsoleFont,
    ) -> Result<Self, TextError> {
        let cell_width = u32::try_from(font.width()).map_err(|_| TextError::ScreenTooSmall)?;
        let cell_height = u32::try_from(font.height()).map_err(|_| TextError::ScreenTooSmall)?;
        if cell_width == 0 || cell_height == 0 {
            return Err(TextError::ScreenTooSmall);
        }
        let columns = screen.width / cell_width;
        let rows = screen.height / cell_height;
        if columns == 0 || rows == 0 {
            return Err(TextError::ScreenTooSmall);
        }
        check_screen(screen)?;
        Ok(Self {
            font,
            columns,
            rows,
            column: 0,
            row: 0,
            foreground: Color::White,
            background: Color::Black,
            bold: false,
            reverse: false,
            underline: false,
            cursor_visible: true,
            cursor_drawn: false,
            autowrap: true,
            application_cursor: false,
            application_keypad: false,
            origin_mode: false,
            insert_mode: false,
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            tab_stops: default_tab_stops(columns),
            pending_wrap: false,
            synchronized: false,
            synchronized_bytes: 0,
            state: STATE_GROUND,
            private_mode: false,
            params: [0; MAX_PARAMS],
            param_count: 0,
            param_value: 0,
            param_seen: false,
            saved_column: 0,
            saved_row: 0,
            saved_foreground: Color::White,
            saved_background: Color::Black,
            saved_bold: false,
            saved_reverse: false,
            saved_underline: false,
            saved_valid: false,
            ink_rows: [0; INK_WORDS],
            utf8: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
            cells: Vec::new(),
            primary_pixels: Vec::new(),
            primary: None,
        })
    }

    /// Reserve mutable terminal storage after the kernel heap is available.
    /// Early boot can draw without it, and starting tracking does not erase the image.
    pub fn enable_cell_tracking(&mut self, storage: CellStorage) {
        self.cells = storage.cells;
        self.primary_pixels = storage.primary_pixels;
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

    /// Whether a completed update may be copied from software storage to scanout.
    #[must_use]
    pub const fn presentation_ready(&self) -> bool {
        !self.synchronized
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

    /// Whether `DECCKM` application cursor-key mode is active.
    #[must_use]
    pub const fn application_cursor(&self) -> bool {
        self.application_cursor
    }

    /// Whether `DECKPAM` application keypad mode is active.
    #[must_use]
    pub const fn application_keypad(&self) -> bool {
        self.application_keypad
    }

    /// Clear the whole screen, reset the cursor, attributes and parser.
    pub fn clear(&mut self, screen: &mut ScreenBuffer<'_>) -> Result<DirtyRows, TextError> {
        check_screen(screen)?;
        let mut dirty = RowDamage::all_for(screen.height, self.cell_height());
        self.reset_terminal(screen, &mut dirty);
        if self.cursor_visible {
            toggle_cell(screen, self.font, self.column, self.row);
            self.cursor_drawn = true;
            dirty.include_range(self.cursor_top(), self.cursor_bottom());
        }
        Ok(dirty.bounds())
    }

    /// Reset terminal state and erase the screen without touching the cursor pixels.
    ///
    /// Shared by the public initial clear and `RIS` (`ESC c`); the caller redraws the cursor cell
    /// once the byte stream has finished if needed.
    fn reset_terminal(&mut self, screen: &mut ScreenBuffer<'_>, dirty: &mut RowDamage) {
        let color = screen.format.encode(Color::Black);
        fill(screen, color);
        self.column = 0;
        self.row = 0;
        self.foreground = Color::White;
        self.background = Color::Black;
        self.bold = false;
        self.reverse = false;
        self.underline = false;
        self.cursor_visible = true;
        self.cursor_drawn = false;
        self.autowrap = true;
        self.application_cursor = false;
        self.application_keypad = false;
        self.origin_mode = false;
        self.insert_mode = false;
        self.scroll_top = 0;
        self.scroll_bottom = self.last_row();
        self.tab_stops = default_tab_stops(self.columns);
        self.pending_wrap = false;
        self.synchronized = false;
        self.synchronized_bytes = 0;
        self.state = STATE_GROUND;
        self.private_mode = false;
        self.saved_valid = false;
        self.ink_rows = [0; INK_WORDS];
        self.utf8_len = 0;
        self.primary = None;
        self.cells.fill(None);
        self.reset_params();
        dirty.include_range(0, screen.height.saturating_sub(1));
    }

    /// Write bytes to the console; returns the pixel rows that changed.
    pub fn write(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        bytes: &[u8],
    ) -> Result<DirtyRows, TextError> {
        self.write_damage(screen, bytes).map(RowDamage::bounds)
    }

    /// Write bytes and retain disjoint damage for deferred presentation.
    pub fn write_damage(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        bytes: &[u8],
    ) -> Result<RowDamage, TextError> {
        check_screen(screen)?;
        let cell_width = u32::try_from(self.font.width()).unwrap_or(u32::MAX);
        if cell_width == 0
            || self.columns > screen.width / cell_width
            || self.rows > screen.height / self.cell_height()
        {
            return Err(TextError::ScreenTooSmall);
        }
        let mut dirty = RowDamage::empty_for(screen.height, self.cell_height());
        if bytes.is_empty() {
            return Ok(dirty);
        }
        if self.cursor_drawn {
            toggle_cell(screen, self.font, self.column, self.row);
            self.cursor_drawn = false;
            dirty.include_range(self.cursor_top(), self.cursor_bottom());
        }
        for &byte in bytes {
            self.feed(screen, byte, &mut dirty);
            if self.synchronized {
                self.synchronized_bytes += 1;
                // A broken writer must not suppress all subsequent console output forever.
                if self.synchronized_bytes >= 65_536 {
                    self.synchronized = false;
                }
            }
        }
        if self.cursor_visible {
            toggle_cell(screen, self.font, self.column, self.row);
            self.cursor_drawn = true;
            dirty.include_range(self.cursor_top(), self.cursor_bottom());
        }
        Ok(dirty)
    }

    fn feed(&mut self, screen: &mut ScreenBuffer<'_>, byte: u8, dirty: &mut RowDamage) {
        match self.state {
            STATE_GROUND => self.ground(screen, byte, dirty),
            STATE_ESCAPE => self.escape(screen, byte, dirty),
            STATE_CSI => self.csi(screen, byte, dirty),
            STATE_STRING => {
                if byte == 0x07 {
                    self.state = STATE_GROUND;
                } else if byte == 0x1b {
                    self.state = STATE_STRING_ESCAPE;
                }
            }
            STATE_STRING_ESCAPE => {
                if byte == b'\\' {
                    self.state = STATE_GROUND;
                } else if byte != 0x1b {
                    self.state = STATE_STRING;
                }
            }
            STATE_CHARSET => self.state = STATE_GROUND,
            _ => self.state = STATE_GROUND,
        }
    }

    fn escape(&mut self, screen: &mut ScreenBuffer<'_>, byte: u8, dirty: &mut RowDamage) {
        self.state = STATE_GROUND;
        match byte {
            b'[' => {
                self.reset_params();
                self.private_mode = false;
                self.state = STATE_CSI;
            }
            b']' => self.state = STATE_STRING,
            b'(' | b')' | b'*' | b'+' | b'-' | b'.' | b'/' => self.state = STATE_CHARSET,
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'=' => self.application_keypad = true,
            b'>' => self.application_keypad = false,
            b'c' => self.reset_terminal(screen, dirty),
            b'D' => {
                self.pending_wrap = false;
                self.advance_row(screen, dirty);
            }
            b'E' => {
                self.pending_wrap = false;
                self.column = 0;
                self.advance_row(screen, dirty);
            }
            b'H' => self.set_tab_stop(),
            b'M' => {
                self.pending_wrap = false;
                if self.row == self.scroll_top {
                    self.scroll_region_down(screen, self.scroll_top, self.scroll_bottom, 1, dirty);
                } else if self.row > 0 {
                    self.row -= 1;
                }
            }
            0x1b => self.state = STATE_ESCAPE,
            _ => {}
        }
    }

    fn ground(&mut self, screen: &mut ScreenBuffer<'_>, byte: u8, dirty: &mut RowDamage) {
        // FreeBSD teken_input_byte: retain the partial scalar across console writes.
        // Validate the completed sequence and let a control/ASCII byte interrupt it.
        if self.utf8_len != 0 {
            if byte & 0xc0 == 0x80 {
                self.utf8[self.utf8_len] = byte;
                self.utf8_len += 1;
                if self.utf8_len == self.utf8_expected {
                    let character = core::str::from_utf8(&self.utf8[..self.utf8_len])
                        .ok()
                        .and_then(|text| text.chars().next())
                        .unwrap_or('\u{fffd}');
                    self.utf8_len = 0;
                    self.put_character(screen, character, dirty);
                }
                return;
            }
            self.utf8_len = 0;
            self.put_character(screen, '\u{fffd}', dirty);
        }
        match byte {
            0x1b => {
                self.state = STATE_ESCAPE;
            }
            0x07 => {}
            b'\r' => {
                self.column = 0;
                self.pending_wrap = false;
            }
            b'\n' | 0x0b | 0x0c => {
                // VT LF/VT/FF are pure index operations: preserve the column.
                self.pending_wrap = false;
                self.advance_row(screen, dirty);
            }
            b'\t' => {
                self.pending_wrap = false;
                self.column = self.next_tab_stop(self.column);
            }
            0x08 => {
                if self.column > 0 {
                    self.column -= 1;
                }
                self.pending_wrap = false;
            }
            0x20..=0x7e => self.put_character(screen, char::from(byte), dirty),
            0xc2..=0xf4 => {
                self.utf8[0] = byte;
                self.utf8_len = 1;
                self.utf8_expected = match byte {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    _ => 4,
                };
            }
            0x80..=0xff => self.put_character(screen, '\u{fffd}', dirty),
            _ => {}
        }
    }

    fn csi(&mut self, screen: &mut ScreenBuffer<'_>, byte: u8, dirty: &mut RowDamage) {
        match byte {
            b'0'..=b'9' => {
                self.param_value = self
                    .param_value
                    .saturating_mul(10)
                    .saturating_add(u16::from(byte - b'0'));
                self.param_seen = true;
            }
            b';' | b':' => self.push_param(),
            b'?' => self.private_mode = true,
            b'<' | b'=' | b'>' | 0x20..=0x2f => {}
            0x40..=0x7e => {
                // NetBSD `wsemul_vt100_output_csi` increments `nargs` on every final byte,
                // committing the pending numeric argument before the handler reads it.
                self.finish_param();
                self.dispatch_csi(screen, byte, dirty);
                self.state = STATE_GROUND;
            }
            b'\x1b' => self.state = STATE_ESCAPE,
            _ => self.state = STATE_GROUND,
        }
    }

    fn dispatch_csi(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        final_byte: u8,
        dirty: &mut RowDamage,
    ) {
        let private = self.private_mode;
        match final_byte {
            b'@' => {
                let count = self.count();
                self.insert_columns(screen, self.row, self.column, count, dirty);
                self.pending_wrap = false;
            }
            b'A' => {
                let count = self.count();
                let in_region = self.row_in_scroll_region();
                self.row = self.limit_row_up(self.row.saturating_sub(count), in_region);
                self.pending_wrap = false;
            }
            b'B' => {
                let count = self.count();
                let in_region = self.row_in_scroll_region();
                self.row = self.limit_row_down(self.row.saturating_add(count), in_region);
                self.pending_wrap = false;
            }
            b'C' | b'a' => {
                let count = self.count();
                self.column = self.column.saturating_add(count).min(self.last_column());
                self.pending_wrap = false;
            }
            b'D' => {
                let count = self.count();
                self.column = self.column.saturating_sub(count);
                self.pending_wrap = false;
            }
            b'E' => {
                let count = self.count();
                let in_region = self.row_in_scroll_region();
                self.row = self.limit_row_down(self.row.saturating_add(count), in_region);
                self.column = 0;
                self.pending_wrap = false;
            }
            b'F' => {
                let count = self.count();
                let in_region = self.row_in_scroll_region();
                self.row = self.limit_row_up(self.row.saturating_sub(count), in_region);
                self.column = 0;
                self.pending_wrap = false;
            }
            b'G' | b'`' => {
                let count = self.count();
                self.column = count.saturating_sub(1).min(self.last_column());
                self.pending_wrap = false;
            }
            b'd' => {
                self.row = self.position_row(self.param(0));
                self.pending_wrap = false;
            }
            b'e' => {
                let count = self.count();
                let in_region = self.row_in_scroll_region();
                self.row = self.limit_row_down(self.row.saturating_add(count), in_region);
                self.pending_wrap = false;
            }
            b'H' | b'f' => {
                let row = self.position_row(self.param(0));
                let column = u32::from(self.param(1).max(1) - 1).min(self.last_column());
                self.row = row;
                self.column = column;
                self.pending_wrap = false;
            }
            b'I' => {
                let count = self.count();
                self.tab_forward(count);
            }
            b'Z' => {
                let count = self.count();
                self.tab_backward(count);
            }
            b'J' => {
                self.pending_wrap = false;
                self.erase_display(screen, self.param(0), dirty);
            }
            b'K' => {
                self.pending_wrap = false;
                self.erase_line(screen, self.param(0), dirty);
            }
            b'L' => {
                let count = self.count();
                if self.row_in_scroll_region() {
                    self.scroll_region_down(screen, self.row, self.scroll_bottom, count, dirty);
                }
                self.pending_wrap = false;
            }
            b'M' => {
                let count = self.count();
                if self.row_in_scroll_region() {
                    self.scroll_region_up(screen, self.row, self.scroll_bottom, count, dirty);
                }
                self.pending_wrap = false;
            }
            b'P' => {
                let count = self.count();
                self.delete_columns(screen, self.row, self.column, count, dirty);
                self.pending_wrap = false;
            }
            b'S' => {
                let count = self.count();
                self.scroll_region_up(screen, self.scroll_top, self.scroll_bottom, count, dirty);
                self.pending_wrap = false;
            }
            b'T' => {
                let count = self.count();
                self.scroll_region_down(screen, self.scroll_top, self.scroll_bottom, count, dirty);
                self.pending_wrap = false;
            }
            b'X' => {
                let count = self.count();
                let end = self.column.saturating_add(count).min(self.columns);
                self.erase_row(screen, self.row, self.column, end, dirty, false);
                self.pending_wrap = false;
            }
            b'm' => self.apply_sgr(),
            b'g' if !private => self.clear_tab_stops(self.param(0)),
            b'r' if !private => self.set_scroll_region(self.param(0), self.param(1)),
            b'h' | b'l' => {
                let enable = final_byte == b'h';
                if private {
                    for index in 0..self.param_count {
                        match self.param(index) {
                            1 => self.application_cursor = enable,
                            6 => self.set_origin_mode(enable),
                            7 => {
                                self.autowrap = enable;
                                if !enable {
                                    self.pending_wrap = false;
                                }
                            }
                            25 => self.cursor_visible = enable,
                            1049 if enable => self.enter_alternate(screen, dirty),
                            1049 => self.leave_alternate(screen, dirty),
                            2026 => {
                                self.synchronized = enable;
                                self.synchronized_bytes = 0;
                            }
                            _ => {}
                        }
                    }
                    if !self.cursor_visible {
                        self.cursor_drawn = false;
                    }
                } else {
                    for index in 0..self.param_count {
                        if let 4 = self.param(index) {
                            self.insert_mode = enable;
                        }
                    }
                }
            }
            b's' if !private => self.save_cursor(),
            b'u' if !private => self.restore_cursor(),
            _ => {}
        }
    }

    fn row_in_scroll_region(&self) -> bool {
        self.row >= self.scroll_top && self.row <= self.scroll_bottom
    }

    fn limit_row_up(&self, row: u32, in_region: bool) -> u32 {
        let floor = if self.origin_mode || in_region {
            self.scroll_top
        } else {
            0
        };
        row.max(floor).min(self.last_row())
    }

    fn limit_row_down(&self, row: u32, in_region: bool) -> u32 {
        let ceiling = if self.origin_mode || in_region {
            self.scroll_bottom
        } else {
            self.last_row()
        };
        row.min(ceiling)
    }

    fn position_row(&self, row: u16) -> u32 {
        let offset = u32::from(row.max(1)) - 1;
        if self.origin_mode {
            self.scroll_top
                .saturating_add(offset)
                .min(self.scroll_bottom)
        } else {
            offset.min(self.last_row())
        }
    }

    fn home_cursor(&mut self) {
        self.column = 0;
        self.row = if self.origin_mode { self.scroll_top } else { 0 };
        self.pending_wrap = false;
    }

    fn set_origin_mode(&mut self, enable: bool) {
        self.origin_mode = enable;
        self.home_cursor();
    }

    /// `DECSTBM` (`CSI top;bottom r`): set the scroll region and home the cursor.
    ///
    /// Follows the teken/wsemul VT100 rule that an invalid or one-row region is ignored; the
    /// cursor moves to the home row, which is origin-relative when `DECOM` is set.
    fn set_scroll_region(&mut self, top: u16, bottom: u16) {
        let top = u32::from(top.max(1));
        let bottom = if bottom == 0 {
            self.rows
        } else {
            u32::from(bottom)
        };
        if top < bottom && bottom <= self.rows {
            self.scroll_top = top - 1;
            self.scroll_bottom = bottom - 1;
            self.home_cursor();
        }
    }

    fn set_tab_stop(&mut self) {
        let column = self.column as usize;
        if column < TAB_COLUMNS
            && let Some(word) = self.tab_stops.get_mut(column / 64)
        {
            *word |= 1u64 << (column % 64);
        }
    }

    fn clear_tab_stops(&mut self, mode: u16) {
        match mode {
            0 => {
                let column = self.column as usize;
                if column < TAB_COLUMNS
                    && let Some(word) = self.tab_stops.get_mut(column / 64)
                {
                    *word &= !(1u64 << (column % 64));
                }
            }
            3 => self.tab_stops = [0; TAB_WORDS],
            _ => {}
        }
    }

    fn is_tab_stop(&self, column: u32) -> bool {
        let index = column as usize;
        if index < TAB_COLUMNS {
            self.tab_stops
                .get(index / 64)
                .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
        } else {
            column.is_multiple_of(TAB_INTERVAL)
        }
    }

    fn next_tab_stop(&self, from: u32) -> u32 {
        if from >= self.last_column() {
            return self.last_column();
        }
        for column in from.saturating_add(1)..self.columns {
            if self.is_tab_stop(column) {
                return column.min(self.last_column());
            }
        }
        self.last_column()
    }

    fn previous_tab_stop(&self, from: u32) -> u32 {
        for column in (0..from.min(self.columns)).rev() {
            if self.is_tab_stop(column) {
                return column;
            }
        }
        0
    }

    fn tab_forward(&mut self, count: u32) {
        for _ in 0..count {
            let next = self.next_tab_stop(self.column);
            if next == self.column {
                break;
            }
            self.column = next;
        }
        self.pending_wrap = false;
    }

    fn tab_backward(&mut self, count: u32) {
        for _ in 0..count {
            let previous = self.previous_tab_stop(self.column);
            if previous == self.column {
                break;
            }
            self.column = previous;
        }
        self.pending_wrap = false;
    }

    fn insert_columns(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        row: u32,
        column: u32,
        count: u32,
        dirty: &mut RowDamage,
    ) {
        let max = self.columns.saturating_sub(column);
        let count = count.min(max);
        if row >= self.rows || count == 0 {
            return;
        }
        let bg = self.colors().1;
        let encoded = screen.format.encode(bg);
        let blank = PaintCell {
            character: ' ',
            foreground: encoded,
            background: encoded,
            bold: false,
            underline: false,
        };
        let height = self.cell_height();
        let bpp = screen.format.bytes_per_pixel();
        let row_bytes = self.font.width() * bpp;
        let count_bytes = count as usize * row_bytes;
        let shift_cells = usize::try_from(self.columns - column - count).unwrap_or(0);
        let shift_bytes = shift_cells * row_bytes;
        let left = column as usize * row_bytes;
        let top = row.saturating_mul(height);
        if let Ok(pitch) = usize::try_from(screen.pitch) {
            for y in 0..height {
                let base = (top + y) as usize * pitch;
                if shift_bytes != 0 {
                    let src = base.saturating_add(left);
                    let dst = src.saturating_add(count_bytes);
                    if dst.saturating_add(shift_bytes) <= screen.pixels.len() {
                        screen.pixels.copy_within(src..src + shift_bytes, dst);
                    }
                }
            }
        }
        self.shift_cell_cache(row, column, count, true);
        for col in column..column + count {
            self.raster_cell(screen, col, row, blank, dirty);
        }
        let had_ink = self.row_has_ink(row) || bg != Color::Black;
        self.set_row_ink(row, had_ink);
        dirty.include_range(top, top.saturating_add(height).saturating_sub(1));
    }

    fn delete_columns(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        row: u32,
        column: u32,
        count: u32,
        dirty: &mut RowDamage,
    ) {
        let max = self.columns.saturating_sub(column);
        let count = count.min(max);
        if row >= self.rows || count == 0 {
            return;
        }
        let bg = self.colors().1;
        let encoded = screen.format.encode(bg);
        let blank = PaintCell {
            character: ' ',
            foreground: encoded,
            background: encoded,
            bold: false,
            underline: false,
        };
        let height = self.cell_height();
        let bpp = screen.format.bytes_per_pixel();
        let cell_bytes = self.font.width() * bpp;
        let count_bytes = count as usize * cell_bytes;
        let shift_cells = usize::try_from(self.columns - column - count).unwrap_or(0);
        let shift_bytes = shift_cells * cell_bytes;
        let left = column as usize * cell_bytes;
        let top = row.saturating_mul(height);
        if let Ok(pitch) = usize::try_from(screen.pitch) {
            for y in 0..height {
                let base = (top + y) as usize * pitch;
                if shift_bytes != 0 {
                    let src = base.saturating_add(left).saturating_add(count_bytes);
                    let dst = base.saturating_add(left);
                    if src.saturating_add(shift_bytes) <= screen.pixels.len() {
                        screen.pixels.copy_within(src..src + shift_bytes, dst);
                    }
                }
            }
        }
        self.shift_cell_cache(row, column, count, false);
        let blank_start = self.columns.saturating_sub(count);
        for col in blank_start..self.columns {
            self.raster_cell(screen, col, row, blank, dirty);
        }
        let had_ink = self.row_has_ink(row) || bg != Color::Black;
        self.set_row_ink(row, had_ink);
        dirty.include_range(top, top.saturating_add(height).saturating_sub(1));
    }

    fn shift_cell_cache(&mut self, row: u32, column: u32, count: u32, right: bool) {
        let columns = usize::try_from(self.columns).unwrap_or(0);
        let rows = usize::try_from(self.rows).unwrap_or(0);
        if columns == 0 || self.cells.len() != columns.saturating_mul(rows) {
            return;
        }
        let base = row as usize * columns;
        let start = column as usize;
        let count = count as usize;
        if right {
            for index in (start..columns.saturating_sub(count)).rev() {
                let value = self.cells.get(base + index).copied().flatten();
                if let Some(slot) = self.cells.get_mut(base + index + count) {
                    *slot = value;
                }
            }
            for index in start..start + count {
                if let Some(slot) = self.cells.get_mut(base + index) {
                    *slot = None;
                }
            }
        } else {
            for index in start..columns.saturating_sub(count) {
                let value = self.cells.get(base + index + count).copied().flatten();
                if let Some(slot) = self.cells.get_mut(base + index) {
                    *slot = value;
                }
            }
            for index in columns.saturating_sub(count)..columns {
                if let Some(slot) = self.cells.get_mut(base + index) {
                    *slot = None;
                }
            }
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
        self.push_param();
    }

    fn param(&self, index: usize) -> u16 {
        self.params.get(index).copied().unwrap_or(0)
    }

    fn count(&self) -> u32 {
        u32::from(self.param(0).max(1))
    }

    fn save_cursor(&mut self) {
        self.saved_column = self.column;
        self.saved_row = self.row;
        self.saved_foreground = self.foreground;
        self.saved_background = self.background;
        self.saved_bold = self.bold;
        self.saved_reverse = self.reverse;
        self.saved_underline = self.underline;
        self.saved_valid = true;
    }

    fn restore_cursor(&mut self) {
        if !self.saved_valid {
            return;
        }
        self.column = self.saved_column.min(self.last_column());
        self.row = self.saved_row.min(self.last_row());
        self.foreground = self.saved_foreground;
        self.background = self.saved_background;
        self.bold = self.saved_bold;
        self.reverse = self.saved_reverse;
        self.underline = self.saved_underline;
        self.pending_wrap = false;
    }

    fn apply_sgr(&mut self) {
        let count = self.param_count;
        if count == 0 {
            self.reset_sgr();
            return;
        }
        let params = self.params;
        let mut index = 0usize;
        while index < count {
            let code = params.get(index).copied().unwrap_or(0);
            match code {
                0 => self.reset_sgr(),
                1 => self.bold = true,
                4 => self.underline = true,
                7 => self.reverse = true,
                22 => self.bold = false,
                24 => self.underline = false,
                27 => self.reverse = false,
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
        self.reverse = false;
        self.underline = false;
    }

    fn enter_alternate(&mut self, screen: &mut ScreenBuffer<'_>, dirty: &mut RowDamage) {
        if self.primary.is_some() || self.primary_pixels.len() != screen.pixels.len() {
            return;
        }
        self.primary_pixels.copy_from_slice(screen.pixels);
        self.primary = Some(PrimaryState {
            column: self.column,
            row: self.row,
            foreground: self.foreground,
            background: self.background,
            bold: self.bold,
            reverse: self.reverse,
            underline: self.underline,
            cursor_visible: self.cursor_visible,
            autowrap: self.autowrap,
            pending_wrap: self.pending_wrap,
            saved: SavedCursor {
                position: (self.saved_column, self.saved_row),
                attributes: self.saved_valid.then_some((
                    self.saved_foreground,
                    self.saved_background,
                    self.saved_bold,
                    self.saved_reverse,
                    self.saved_underline,
                )),
            },
            ink_rows: self.ink_rows,
            scroll_top: self.scroll_top,
            scroll_bottom: self.scroll_bottom,
            origin_mode: self.origin_mode,
            insert_mode: self.insert_mode,
            tab_stops: self.tab_stops,
        });
        self.column = 0;
        self.row = 0;
        self.pending_wrap = false;
        self.scroll_top = 0;
        self.scroll_bottom = self.last_row();
        self.origin_mode = false;
        self.insert_mode = false;
        self.tab_stops = default_tab_stops(self.columns);
        self.saved_valid = false;
        self.ink_rows.fill(0);
        self.cells.fill(None);
        fill(screen, screen.format.encode(self.colors().1));
        if self.colors().1 != Color::Black {
            self.ink_rows.fill(u64::MAX);
        }
        dirty.include_range(0, screen.height - 1);
    }

    fn leave_alternate(&mut self, screen: &mut ScreenBuffer<'_>, dirty: &mut RowDamage) {
        let Some(primary) = self.primary.take() else {
            return;
        };
        screen.pixels.copy_from_slice(&self.primary_pixels);
        self.column = primary.column;
        self.row = primary.row;
        self.foreground = primary.foreground;
        self.background = primary.background;
        self.bold = primary.bold;
        self.reverse = primary.reverse;
        self.underline = primary.underline;
        self.cursor_visible = primary.cursor_visible;
        self.autowrap = primary.autowrap;
        self.pending_wrap = primary.pending_wrap;
        (self.saved_column, self.saved_row) = primary.saved.position;
        self.saved_valid = primary.saved.attributes.is_some();
        if let Some((foreground, background, bold, reverse, underline)) = primary.saved.attributes {
            self.saved_foreground = foreground;
            self.saved_background = background;
            self.saved_bold = bold;
            self.saved_reverse = reverse;
            self.saved_underline = underline;
        }
        self.ink_rows = primary.ink_rows;
        self.scroll_top = primary.scroll_top;
        self.scroll_bottom = primary.scroll_bottom;
        self.origin_mode = primary.origin_mode;
        self.insert_mode = primary.insert_mode;
        self.tab_stops = primary.tab_stops;
        self.cells.fill(None);
        dirty.include_range(0, screen.height - 1);
    }

    fn colors(&self) -> (Color, Color) {
        if self.reverse {
            (self.background, self.foreground)
        } else {
            (self.foreground, self.background)
        }
    }

    fn erase_display(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        argument: u16,
        dirty: &mut RowDamage,
    ) {
        match argument {
            0 => {
                self.erase_row(screen, self.row, self.column, self.columns, dirty, true);
                for row in self.row.saturating_add(1)..self.rows {
                    self.erase_row(screen, row, 0, self.columns, dirty, true);
                }
            }
            1 => {
                for row in 0..self.row {
                    self.erase_row(screen, row, 0, self.columns, dirty, true);
                }
                let end = self.column.saturating_add(1).min(self.columns);
                self.erase_row(screen, self.row, 0, end, dirty, false);
            }
            2 => {
                for row in 0..self.rows {
                    self.erase_row(screen, row, 0, self.columns, dirty, true);
                }
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, screen: &mut ScreenBuffer<'_>, argument: u16, dirty: &mut RowDamage) {
        match argument {
            0 => {
                let end = self.columns;
                self.erase_row(screen, self.row, self.column, end, dirty, true);
            }
            1 => {
                let end = self.column.saturating_add(1).min(self.columns);
                self.erase_row(screen, self.row, 0, end, dirty, false);
            }
            2 => self.erase_row(screen, self.row, 0, self.columns, dirty, true),
            _ => {}
        }
    }

    fn erase_row(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        row: u32,
        start: u32,
        end: u32,
        dirty: &mut RowDamage,
        whole_row: bool,
    ) {
        let end = end.min(self.columns);
        if row >= self.rows || start >= end {
            return;
        }
        let (_, bg) = self.colors();
        let full = start == 0 && end == self.columns;
        if full && bg == Color::Black && !self.row_has_ink(row) {
            return;
        }
        for column in start..end {
            self.raster_cell(
                screen,
                column,
                row,
                PaintCell {
                    character: ' ',
                    foreground: screen.format.encode(bg),
                    background: screen.format.encode(bg),
                    bold: false,
                    underline: false,
                },
                dirty,
            );
        }
        if bg != Color::Black {
            // Non-black erase paints visible background pixels; a later black erase must not
            // skip this row on the assumption that it is still blank.
            self.set_row_ink(row, true);
        } else if whole_row && full {
            self.set_row_ink(row, false);
        }
    }

    fn put_character(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        character: char,
        dirty: &mut RowDamage,
    ) {
        if self.pending_wrap && self.autowrap {
            self.column = 0;
            self.advance_row(screen, dirty);
            self.pending_wrap = false;
        }
        let (fg, bg) = self.colors();
        if self.insert_mode {
            self.insert_columns(screen, self.row, self.column, 1, dirty);
        }
        if character != ' ' || bg != Color::Black || self.underline {
            self.set_row_ink(self.row, true);
        }
        self.raster_cell(
            screen,
            self.column,
            self.row,
            PaintCell {
                character,
                foreground: screen
                    .format
                    .encode(if character == ' ' && !self.underline {
                        bg
                    } else {
                        fg
                    }),
                background: screen.format.encode(bg),
                bold: self.bold,
                underline: self.underline,
            },
            dirty,
        );
        if self.column < self.last_column() {
            self.column += 1;
        } else if self.autowrap {
            self.pending_wrap = true;
        }
    }

    fn advance_row(&mut self, screen: &mut ScreenBuffer<'_>, dirty: &mut RowDamage) {
        if self.row == self.scroll_bottom {
            self.scroll_region_up(screen, self.scroll_top, self.scroll_bottom, 1, dirty);
            return;
        }
        self.row = self.row.saturating_add(1).min(self.last_row());
    }

    /// Scroll a bounded text-row region upward by `count` rows.
    ///
    /// Follows FreeBSD `sys/teken/teken_subr.h` (`teken_subr_do_scroll`) and NetBSD
    /// `sys/dev/wscons/wsemul_vt100_subr.c` (`wsemul_vt100_scroll`): only rows inside the
    /// region move; vacated rows are filled with the active background attribute.
    fn scroll_region_up(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        top: u32,
        bottom: u32,
        count: u32,
        dirty: &mut RowDamage,
    ) {
        if top > bottom || bottom >= self.rows || count == 0 {
            return;
        }
        let height = self.cell_height();
        let pitch = usize::try_from(screen.pitch).unwrap_or(0);
        let bpp = screen.format.bytes_per_pixel();
        let row_bytes = match pitch.checked_mul(usize::try_from(height).unwrap_or(0)) {
            Some(bytes) if pitch != 0 && bpp != 0 => bytes,
            _ => return,
        };
        let region_rows = bottom - top + 1;
        let count = count.min(region_rows);
        let moved_rows = region_rows - count;
        let top_pixel = top.saturating_mul(height);
        let bottom_pixel = bottom
            .saturating_add(1)
            .saturating_mul(height)
            .min(screen.height);
        let region_start = usize::try_from(top).unwrap_or(usize::MAX);
        let region_start = region_start.saturating_mul(row_bytes);
        let moved_bytes = usize::try_from(moved_rows)
            .unwrap_or(usize::MAX)
            .saturating_mul(row_bytes);
        if region_start.saturating_add(
            usize::try_from(region_rows)
                .unwrap_or(usize::MAX)
                .saturating_mul(row_bytes),
        ) > screen.pixels.len()
        {
            return;
        }
        if moved_bytes != 0 {
            screen.pixels.copy_within(
                region_start.saturating_add(
                    usize::try_from(count)
                        .unwrap_or(0)
                        .saturating_mul(row_bytes),
                )
                    ..region_start
                        .saturating_add(
                            usize::try_from(count)
                                .unwrap_or(0)
                                .saturating_mul(row_bytes),
                        )
                        .saturating_add(moved_bytes),
                region_start,
            );
        }
        let bg = self.colors().1;
        let color = screen.format.encode(bg);
        let fill_top = top + moved_rows;
        let fill_first = fill_top.saturating_mul(height);
        fill_rows(screen, fill_first, bottom_pixel, color);
        for row in top..=bottom {
            self.set_row_ink(row, row < fill_top || bg != Color::Black);
        }
        self.cells.fill(None);
        if bottom_pixel > top_pixel {
            dirty.include_range(top_pixel, bottom_pixel.saturating_sub(1));
        }
    }

    /// Scroll a bounded text-row region downward by `count` rows.
    fn scroll_region_down(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        top: u32,
        bottom: u32,
        count: u32,
        dirty: &mut RowDamage,
    ) {
        if top > bottom || bottom >= self.rows || count == 0 {
            return;
        }
        let height = self.cell_height();
        let pitch = usize::try_from(screen.pitch).unwrap_or(0);
        let bpp = screen.format.bytes_per_pixel();
        let row_bytes = match pitch.checked_mul(usize::try_from(height).unwrap_or(0)) {
            Some(bytes) if pitch != 0 && bpp != 0 => bytes,
            _ => return,
        };
        let region_rows = bottom - top + 1;
        let count = count.min(region_rows);
        let moved_rows = region_rows - count;
        let top_pixel = top.saturating_mul(height);
        let bottom_pixel = bottom
            .saturating_add(1)
            .saturating_mul(height)
            .min(screen.height);
        let region_start = usize::try_from(top)
            .unwrap_or(usize::MAX)
            .saturating_mul(row_bytes);
        let region_bytes = usize::try_from(region_rows)
            .unwrap_or(usize::MAX)
            .saturating_mul(row_bytes);
        if region_start.saturating_add(region_bytes) > screen.pixels.len() {
            return;
        }
        let moved_bytes = usize::try_from(moved_rows)
            .unwrap_or(usize::MAX)
            .saturating_mul(row_bytes);
        if moved_bytes != 0 {
            let shift = usize::try_from(count)
                .unwrap_or(0)
                .saturating_mul(row_bytes);
            screen.pixels.copy_within(
                region_start..region_start.saturating_add(moved_bytes),
                region_start.saturating_add(shift),
            );
        }
        let bg = self.colors().1;
        let color = screen.format.encode(bg);
        let fill_first = top.saturating_mul(height);
        let fill_last = (top + count).saturating_mul(height).min(bottom_pixel);
        fill_rows(screen, fill_first, fill_last, color);
        for row in top..=bottom {
            self.set_row_ink(row, row >= top + count || bg != Color::Black);
        }
        self.cells.fill(None);
        if bottom_pixel > top_pixel {
            dirty.include_range(top_pixel, bottom_pixel.saturating_sub(1));
        }
    }

    fn raster_cell(
        &mut self,
        screen: &mut ScreenBuffer<'_>,
        column: u32,
        row: u32,
        cell: PaintCell,
        dirty: &mut RowDamage,
    ) {
        // FreeBSD vtbuf_putchar/vt_fb_bitblt_text: a repeated glyph and attributes
        // have no bitmap work, even when an application rewrites the same cell.
        let index = row as usize * self.columns as usize + column as usize;
        if let Some(previous) = self.cells.get_mut(index) {
            if *previous == Some(cell) {
                return;
            }
            *previous = Some(cell);
        }
        let width = self.font.width();
        let height = self.font.height();
        let left = column.saturating_mul(width as u32);
        let top = row.saturating_mul(height as u32);
        let fg = cell.foreground.to_le_bytes();
        let bg = cell.background.to_le_bytes();
        let bpp = screen.format.bytes_per_pixel();
        let underline_bits = if width >= 32 {
            u32::MAX
        } else {
            (1u32 << width) - 1
        };
        let mut changed = false;
        for offset in 0..height {
            let bits = if cell.underline && offset == height - 1 {
                underline_bits
            } else {
                self.font.glyph_row(cell.character, offset, cell.bold)
            };
            let start = (top as usize + offset) * screen.pitch as usize + left as usize * bpp;
            let pixels = &mut screen.pixels[start..start + width * bpp];
            for (x, pixel) in pixels.chunks_exact_mut(bpp).enumerate() {
                let color = if bits & (1u32 << (width - 1 - x)) != 0 {
                    &fg[..bpp]
                } else {
                    &bg[..bpp]
                };
                if pixel != color {
                    pixel.copy_from_slice(color);
                    changed = true;
                }
            }
        }
        if changed {
            dirty.include_range(top, top.saturating_add(height as u32 - 1));
        }
    }

    fn row_has_ink(&self, row: u32) -> bool {
        let index = usize::try_from(row).unwrap_or(usize::MAX);
        if index >= MAX_TRACKED_ROWS {
            return true;
        }
        self.ink_rows
            .get(index / 64)
            .is_none_or(|word| word & (1u64 << (index % 64)) != 0)
    }

    fn set_row_ink(&mut self, row: u32, ink: bool) {
        let index = usize::try_from(row).unwrap_or(usize::MAX);
        if index >= MAX_TRACKED_ROWS {
            return;
        }
        if let Some(word) = self.ink_rows.get_mut(index / 64) {
            let mask = 1u64 << (index % 64);
            if ink {
                *word |= mask;
            } else {
                *word &= !mask;
            }
        }
    }

    fn cell_height(&self) -> u32 {
        u32::try_from(self.font.height()).unwrap_or(u32::MAX)
    }

    fn cursor_row(&self) -> u32 {
        self.row.saturating_mul(self.cell_height())
    }

    fn cursor_top(&self) -> u32 {
        self.cursor_row()
    }

    fn cursor_bottom(&self) -> u32 {
        self.cursor_row()
            .saturating_add(self.cell_height())
            .saturating_sub(1)
    }

    fn last_column(&self) -> u32 {
        self.columns.saturating_sub(1)
    }

    fn last_row(&self) -> u32 {
        self.rows.saturating_sub(1)
    }
}

fn default_tab_stops(columns: u32) -> [u64; TAB_WORDS] {
    let mut stops = [0u64; TAB_WORDS];
    let mut column = 0u32;
    while column < columns && (column as usize) < TAB_COLUMNS {
        stops[column as usize / 64] |= 1u64 << (column % 64);
        column = column.saturating_add(TAB_INTERVAL);
    }
    stops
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

fn toggle_cell(screen: &mut ScreenBuffer<'_>, font: &ConsoleFont, column: u32, row: u32) {
    let width = u32::try_from(font.width()).unwrap_or(0);
    let height = u32::try_from(font.height()).unwrap_or(0);
    if width == 0 || height == 0 {
        return;
    }
    let left = column.saturating_mul(width);
    let top = row.saturating_mul(height);
    let mask = match screen.format {
        PixelFormat::Rgb888 => 0x00ff_ffff,
        PixelFormat::Rgb565 => 0xffff,
        PixelFormat::Indexed8 => 0xff,
    };
    for y in top..top.saturating_add(height) {
        for x in left..left.saturating_add(width) {
            xor_pixel(screen, x, y, mask);
        }
    }
}

fn xor_pixel(screen: &mut ScreenBuffer<'_>, x: u32, y: u32, mask: u32) {
    if x >= screen.width || y >= screen.height {
        return;
    }
    let bytes = screen.format.bytes_per_pixel();
    let Some(offset) = pixel_offset(screen, x, y) else {
        return;
    };
    let end = offset.saturating_add(bytes);
    let Some(slot) = screen.pixels.get_mut(offset..end) else {
        return;
    };
    match bytes {
        4 => {
            let value = mask.to_le_bytes();
            for index in 0..3 {
                slot[index] ^= value[index];
            }
        }
        2 => {
            let value = (mask as u16).to_le_bytes();
            slot[0] ^= value[0];
            slot[1] ^= value[1];
        }
        _ => slot[0] ^= mask as u8,
    }
}

fn pixel_offset(screen: &ScreenBuffer<'_>, x: u32, y: u32) -> Option<usize> {
    let bytes = screen.format.bytes_per_pixel();
    usize::try_from(y)
        .ok()
        .and_then(|row| row.checked_mul(usize::try_from(screen.pitch).ok()?))
        .and_then(|base| {
            usize::try_from(x)
                .ok()
                .and_then(|column| column.checked_mul(bytes))
                .and_then(|column| base.checked_add(column))
        })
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
