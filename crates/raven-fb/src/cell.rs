// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Authoritative logical terminal cells, dirty-cell tracking and cell rasterisation.
//!
//! The console keeps a primary cell grid and a saved cell grid. Alternate-screen entry swaps
//! the two grids instead of copying pixels. Parser writes only update cells and mark them dirty;
//! completed updates rasterise the dirty cells directly into the caller's [`ScreenBuffer`].
//! Early boot can provide bounded static cell slices before the kernel heap exists.

extern crate alloc;

use alloc::vec::Vec;

use super::font::ConsoleFont;
use super::pixel::Color;
use super::present::{ConsoleLayout, DirtyRect, MAX_CELLS};
use super::text::{ScreenBuffer, TextError};

/// One complete terminal cell in semantic colour space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaintCell {
    /// Character displayed in this cell.
    pub character: char,
    /// Foreground colour.
    pub foreground: Color,
    /// Background colour.
    pub background: Color,
    /// Select the native bold face.
    pub bold: bool,
    /// Draw a full-width underline on the last cell row.
    pub underline: bool,
}

impl PaintCell {
    /// All-zero placeholder for bounded static early storage; overwritten before use.
    pub const EMPTY: Self = Self {
        character: '\0',
        foreground: Color::Black,
        background: Color::Black,
        bold: false,
        underline: false,
    };

    /// Blank black cell used by initial screens and static early storage.
    pub const BLANK: Self = Self {
        character: ' ',
        foreground: Color::Black,
        background: Color::Black,
        bold: false,
        underline: false,
    };

    /// Blank cell filled with `background`.
    #[must_use]
    pub const fn blank(background: Color) -> Self {
        Self {
            character: ' ',
            foreground: background,
            background,
            bold: false,
            underline: false,
        }
    }
}

/// One changed cell copied into a bounded presentation snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellChange {
    /// Cell index in row-major order (`row * columns + column`).
    pub index: u32,
    /// Cell contents at snapshot time.
    pub cell: PaintCell,
}

const DIRTY_WORDS: usize = MAX_CELLS.div_ceil(64);

enum CellBuffer {
    Owned(Vec<PaintCell>),
    Static(&'static mut [PaintCell]),
}

impl CellBuffer {
    fn as_slice(&self) -> &[PaintCell] {
        match self {
            Self::Owned(cells) => cells,
            Self::Static(cells) => cells,
        }
    }

    fn as_mut_slice(&mut self) -> &mut [PaintCell] {
        match self {
            Self::Owned(cells) => cells,
            Self::Static(cells) => cells,
        }
    }

    fn swap(&mut self, other: &mut Self) {
        match (self, other) {
            (Self::Owned(left), Self::Owned(right)) => core::mem::swap(left, right),
            (Self::Static(left), Self::Static(right)) => core::mem::swap(left, right),
            _ => {}
        }
    }
}

/// Two logical screen grids (active + saved/alternate) with per-cell dirty bits.
pub struct ScreenCells {
    columns: u32,
    rows: u32,
    active: CellBuffer,
    saved: CellBuffer,
    dirty: [u64; DIRTY_WORDS],
}

impl core::fmt::Debug for ScreenCells {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ScreenCells")
            .field("columns", &self.columns)
            .field("rows", &self.rows)
            .field("cells", &self.len())
            .finish()
    }
}

impl ScreenCells {
    /// Allocate two heap-backed grids for a `columns x rows` console.
    pub fn owned(columns: u32, rows: u32) -> Result<Self, TextError> {
        let len = checked_cell_count(columns, rows)?;
        let mut active = Vec::new();
        active
            .try_reserve_exact(len)
            .map_err(|_| TextError::OutOfMemory)?;
        active.resize(len, PaintCell::BLANK);
        let mut saved = Vec::new();
        saved
            .try_reserve_exact(len)
            .map_err(|_| TextError::OutOfMemory)?;
        saved.resize(len, PaintCell::BLANK);
        Ok(Self::new(
            columns,
            rows,
            CellBuffer::Owned(active),
            CellBuffer::Owned(saved),
        ))
    }

    /// Use caller-provided bounded static grids, for early boot before the heap exists.
    pub fn from_static(
        columns: u32,
        rows: u32,
        active: &'static mut [PaintCell],
        saved: &'static mut [PaintCell],
    ) -> Result<Self, TextError> {
        let len = checked_cell_count(columns, rows)?;
        if active.len() < len || saved.len() < len {
            return Err(TextError::ScreenTooSmall);
        }
        let active = &mut active[..len];
        let saved = &mut saved[..len];
        active.fill(PaintCell::BLANK);
        saved.fill(PaintCell::BLANK);
        Ok(Self::new(
            columns,
            rows,
            CellBuffer::Static(active),
            CellBuffer::Static(saved),
        ))
    }

    fn new(columns: u32, rows: u32, active: CellBuffer, saved: CellBuffer) -> Self {
        Self {
            columns,
            rows,
            active,
            saved,
            dirty: [0; DIRTY_WORDS],
        }
    }

    /// Number of cells per screen.
    #[must_use]
    pub fn len(&self) -> usize {
        (self.columns as usize).saturating_mul(self.rows as usize)
    }

    /// True when the grid has no cells.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Columns in the grid.
    #[must_use]
    pub fn columns(&self) -> u32 {
        self.columns
    }

    /// Rows in the grid.
    #[must_use]
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Read one cell by row-major index.
    #[must_use]
    pub fn cell(&self, index: usize) -> Option<PaintCell> {
        self.active.as_slice().get(index).copied()
    }

    /// Replace one cell and mark it dirty only when its rendered contents changed.
    pub fn set(&mut self, index: usize, cell: PaintCell) -> bool {
        let Some(slot) = self.active.as_mut_slice().get_mut(index) else {
            return false;
        };
        if *slot == cell {
            return false;
        }
        *slot = cell;
        self.mark(index);
        true
    }

    /// Mark one valid cell dirty for the next presentation snapshot.
    pub fn mark(&mut self, index: usize) {
        if index < self.len()
            && let Some(word) = self.dirty.get_mut(index / 64)
        {
            *word |= 1u64 << (index % 64);
        }
    }

    /// Mark every cell dirty.
    pub fn mark_all_dirty(&mut self) {
        let len = self.len();
        self.dirty.fill(0);
        let words = len.div_ceil(64);
        for word in self.dirty.iter_mut().take(words) {
            *word = u64::MAX;
        }
        let tail = len % 64;
        if tail != 0
            && let Some(last) = self.dirty.get_mut(words.saturating_sub(1))
        {
            *last &= (1u64 << tail) - 1;
        }
    }

    /// Return whether any cell is currently marked dirty.
    #[must_use]
    pub fn has_dirty(&self) -> bool {
        self.dirty.iter().any(|word| *word != 0)
    }

    /// Clear all dirty marks after a successful render or snapshot.
    pub fn clear_dirty(&mut self) {
        self.dirty.fill(0);
    }

    /// Copy the active cell grid into a caller-owned logical history slice.
    pub fn copy_active(&self, out: &mut [PaintCell]) -> bool {
        if out.len() < self.len() {
            return false;
        }
        out[..self.len()].copy_from_slice(self.active.as_slice());
        true
    }

    /// Fill the active screen with `cell`, marking only cells whose contents changed.
    pub fn fill_active(&mut self, cell: PaintCell) {
        for index in 0..self.len() {
            self.set(index, cell);
        }
    }

    /// Swap the active grid with the saved primary/alternate grid.
    pub fn swap_screens(&mut self) {
        self.active.swap(&mut self.saved);
    }

    /// Shift cells right within one row and fill `count` inserted columns with `blank`.
    pub fn insert_columns(&mut self, row: u32, column: u32, count: u32, blank: PaintCell) -> bool {
        let columns = self.columns as usize;
        let row = row as usize;
        let column = column as usize;
        if columns == 0 || row >= self.rows as usize || column >= columns || count == 0 {
            return false;
        }
        let count = (count as usize).min(columns - column);
        let start = row * columns;
        {
            let slice = &self.active.as_slice()[start..start + columns];
            for offset in column..columns {
                let old = slice[offset];
                let new = if offset < column + count {
                    blank
                } else {
                    slice[offset - count]
                };
                if old != new {
                    mark_bit(&mut self.dirty, start + offset);
                }
            }
        }
        let slice = &mut self.active.as_mut_slice()[start..start + columns];
        if count < columns - column {
            slice.copy_within(column..columns - count, column + count);
        }
        slice[column..column + count].fill(blank);
        true
    }

    /// Shift cells left within one row and blank the trailing columns.
    pub fn delete_columns(&mut self, row: u32, column: u32, count: u32, blank: PaintCell) -> bool {
        let columns = self.columns as usize;
        let row = row as usize;
        let column = column as usize;
        if columns == 0 || row >= self.rows as usize || column >= columns || count == 0 {
            return false;
        }
        let count = (count as usize).min(columns - column);
        let start = row * columns;
        {
            let slice = &self.active.as_slice()[start..start + columns];
            for offset in column..columns {
                let old = slice[offset];
                let new = if offset + count < columns {
                    slice[offset + count]
                } else {
                    blank
                };
                if old != new {
                    mark_bit(&mut self.dirty, start + offset);
                }
            }
        }
        let slice = &mut self.active.as_mut_slice()[start..start + columns];
        if column + count < columns {
            slice.copy_within(column + count..columns, column);
        }
        let blank_start = columns - count;
        slice[blank_start..columns].fill(blank);
        true
    }

    /// Shift text rows upward inside `[top, bottom]` and blank the vacated rows.
    pub fn scroll_rows_up(&mut self, top: u32, bottom: u32, count: u32, blank: PaintCell) -> bool {
        self.shift_rows(top, bottom, count, blank, true)
    }

    /// Shift text rows downward inside `[top, bottom]` and blank the vacated rows.
    pub fn scroll_rows_down(
        &mut self,
        top: u32,
        bottom: u32,
        count: u32,
        blank: PaintCell,
    ) -> bool {
        self.shift_rows(top, bottom, count, blank, false)
    }

    fn shift_rows(
        &mut self,
        top: u32,
        bottom: u32,
        count: u32,
        blank: PaintCell,
        up: bool,
    ) -> bool {
        let columns = self.columns as usize;
        let rows = self.rows as usize;
        let top = top as usize;
        let bottom = bottom as usize;
        if columns == 0 || top > bottom || bottom >= rows || count == 0 {
            return false;
        }
        let region_rows = bottom - top + 1;
        let count = (count as usize).min(region_rows);
        let moved_rows = region_rows - count;
        let region_start = top * columns;
        let region_len = region_rows * columns;
        let moved_cells = moved_rows * columns;
        let shift_cells = count * columns;
        {
            let slice = &self.active.as_slice()[region_start..region_start + region_len];
            for row_offset in 0..region_rows {
                for column in 0..columns {
                    let offset = row_offset * columns + column;
                    let old = slice[offset];
                    let new = if up {
                        if row_offset < moved_rows {
                            slice[(row_offset + count) * columns + column]
                        } else {
                            blank
                        }
                    } else if row_offset < count {
                        blank
                    } else {
                        slice[(row_offset - count) * columns + column]
                    };
                    if old != new {
                        mark_bit(&mut self.dirty, region_start + offset);
                    }
                }
            }
        }
        let slice = &mut self.active.as_mut_slice()[region_start..region_start + region_len];
        if up {
            if moved_cells != 0 {
                slice.copy_within(shift_cells..shift_cells + moved_cells, 0);
            }
            slice[moved_cells..region_len].fill(blank);
        } else {
            if moved_cells != 0 {
                slice.copy_within(0..moved_cells, shift_cells);
            }
            slice[..shift_cells].fill(blank);
        }
        true
    }

    /// Iterate dirty cells in ascending row-major index order.
    #[must_use]
    pub fn dirty_iter(&self) -> DirtyCellIter<'_> {
        DirtyCellIter {
            cells: self,
            next_bit: 0,
            len: self.len(),
        }
    }

    /// Append all dirty cells to a bounded snapshot buffer and clear the dirty marks.
    ///
    /// Returns `Err(TextError::OutOfMemory)` without clearing dirty marks when `out` does not
    /// have capacity for the complete change set.
    pub fn snapshot_dirty(&mut self, out: &mut Vec<CellChange>) -> Result<usize, TextError> {
        let count = self.dirty_iter().count();
        if out.len().saturating_add(count) > out.capacity() {
            return Err(TextError::OutOfMemory);
        }
        for change in self.dirty_iter() {
            out.push(change);
        }
        self.clear_dirty();
        Ok(count)
    }
}

fn mark_bit(dirty: &mut [u64], index: usize) {
    if let Some(word) = dirty.get_mut(index / 64) {
        *word |= 1u64 << (index % 64);
    }
}

fn checked_cell_count(columns: u32, rows: u32) -> Result<usize, TextError> {
    let columns = usize::try_from(columns).map_err(|_| TextError::ScreenTooSmall)?;
    let rows = usize::try_from(rows).map_err(|_| TextError::ScreenTooSmall)?;
    let len = columns.checked_mul(rows).ok_or(TextError::ScreenTooSmall)?;
    if len == 0 || len > MAX_CELLS {
        return Err(TextError::ScreenTooSmall);
    }
    Ok(len)
}

/// Ascending iterator over dirty cells without allocation.
pub struct DirtyCellIter<'a> {
    cells: &'a ScreenCells,
    next_bit: usize,
    len: usize,
}

impl Iterator for DirtyCellIter<'_> {
    type Item = CellChange;

    fn next(&mut self) -> Option<Self::Item> {
        while self.next_bit < self.len {
            let word_index = self.next_bit / 64;
            let bit = self.next_bit % 64;
            let word = self.cells.dirty.get(word_index).copied()? & (!0u64 << bit);
            if word == 0 {
                self.next_bit = (word_index + 1) * 64;
                continue;
            }
            let index = word_index * 64 + word.trailing_zeros() as usize;
            self.next_bit = index + 1;
            if index >= self.len {
                return None;
            }
            return Some(CellChange {
                index: index as u32,
                cell: self.cells.active.as_slice()[index],
            });
        }
        None
    }
}

/// Validate a physical presentation target for a cell layout.
fn validate_target(
    target: &ScreenBuffer<'_>,
    layout: ConsoleLayout,
    columns: u32,
    rows: u32,
) -> Result<(), TextError> {
    let cell_width = u32::try_from(layout.font.width()).map_err(|_| TextError::ScreenTooSmall)?;
    let cell_height = u32::try_from(layout.font.height()).map_err(|_| TextError::ScreenTooSmall)?;
    if cell_width == 0
        || cell_height == 0
        || columns == 0
        || rows == 0
        || layout.width != columns.saturating_mul(cell_width)
        || layout.height != rows.saturating_mul(cell_height)
    {
        return Err(TextError::ScreenTooSmall);
    }
    let bpp = target.format.bytes_per_pixel();
    let row_bytes = target
        .width
        .checked_mul(bpp as u32)
        .ok_or(TextError::ScreenTooSmall)?;
    if u64::from(target.pitch) < u64::from(row_bytes)
        || u64::from(target.pitch)
            .checked_mul(u64::from(target.height))
            .is_none_or(|length| length > target.pixels.len() as u64)
    {
        return Err(TextError::ScreenTooSmall);
    }
    if layout.scale == 0
        || layout
            .width
            .checked_mul(layout.scale)
            .and_then(|width| layout.x.checked_add(width))
            .is_none_or(|right| right > target.width)
        || layout
            .height
            .checked_mul(layout.scale)
            .and_then(|height| layout.y.checked_add(height))
            .is_none_or(|bottom| bottom > target.height)
    {
        return Err(TextError::ScreenTooSmall);
    }
    Ok(())
}

/// One cell rendering surface: logical grid dimensions, cursor overlay and placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellSurface {
    /// Logical columns in the cell grid.
    pub columns: u32,
    /// Logical rows in the cell grid.
    pub rows: u32,
    /// Visible cursor cell, overlaid with XOR.
    pub cursor: Option<(u32, u32)>,
    /// Native placement and font selection.
    pub layout: ConsoleLayout,
}

/// Rasterise an ascending stream of changed cells directly into `target`.
///
/// Consecutive dirty cells on one text row are coalesced into one horizontal run; only that
/// run is reported to `on_rect`, so the caller can clean the exact scanout cache spans touched.
pub fn render_cell_changes<I>(
    changes: I,
    surface: CellSurface,
    target: &mut ScreenBuffer<'_>,
    on_rect: impl FnMut(DirtyRect),
) -> Result<bool, TextError>
where
    I: Iterator<Item = CellChange>,
{
    render_filtered(changes, surface, |_| true, target, on_rect)
}

/// Rasterise changed cells after filtering against the last presented logical cell grid.
///
/// `presented = None` forces every change to render (initial presentation or error recovery).
/// Cells that returned to their already displayed content are skipped, as are cursor-only
/// changes on cells whose overlay did not change.
pub fn render_cell_changes_filtered<I>(
    changes: I,
    surface: CellSurface,
    presented: Option<&[PaintCell]>,
    presented_cursor: Option<(u32, u32)>,
    target: &mut ScreenBuffer<'_>,
    on_rect: impl FnMut(DirtyRect),
) -> Result<bool, TextError>
where
    I: Iterator<Item = CellChange>,
{
    let total = (surface.columns as usize)
        .checked_mul(surface.rows as usize)
        .ok_or(TextError::ScreenTooSmall)?;
    if let Some(grid) = presented
        && grid.len() != total
    {
        return Err(TextError::ScreenTooSmall);
    }
    render_filtered(
        changes,
        surface,
        |change| {
            let Some(grid) = presented else {
                return true;
            };
            let index = change.index as usize;
            let cell_changed = grid.get(index) != Some(&change.cell);
            let row = change.index / surface.columns;
            let column = change.index % surface.columns;
            let cursor_changed = (surface.cursor == Some((column, row)))
                != (presented_cursor == Some((column, row)));
            cell_changed || cursor_changed
        },
        target,
        on_rect,
    )
}

fn render_filtered<I, F>(
    changes: I,
    surface: CellSurface,
    mut keep: F,
    target: &mut ScreenBuffer<'_>,
    mut on_rect: impl FnMut(DirtyRect),
) -> Result<bool, TextError>
where
    I: Iterator<Item = CellChange>,
    F: FnMut(CellChange) -> bool,
{
    validate_target(target, surface.layout, surface.columns, surface.rows)?;
    let font = surface.layout.font;
    let total = (surface.columns as usize)
        .checked_mul(surface.rows as usize)
        .ok_or(TextError::ScreenTooSmall)?;
    let mut changed = false;
    let mut run: Option<(u32, u32, u32, u32)> = None; // row, start_col, end_col, previous_index
    for change in changes {
        let index = change.index as usize;
        if index >= total {
            return Err(TextError::ScreenTooSmall);
        }
        if !keep(change) {
            if let Some((row, start, end, _)) = run.take() {
                emit_run(surface, row, start, end, &mut on_rect)?;
            }
            continue;
        }
        let row = change.index / surface.columns;
        let column = change.index % surface.columns;
        let continue_run = matches!(run, Some((run_row, _, _, previous))
            if run_row == row && change.index == previous.saturating_add(1));
        if !continue_run {
            if let Some((old_row, start, end, _)) = run.take() {
                emit_run(surface, old_row, start, end, &mut on_rect)?;
            }
            run = Some((row, column, column + 1, change.index));
        } else if let Some((_, _, end, previous)) = run.as_mut() {
            *end = column + 1;
            *previous = change.index;
        }
        rasterize_cell(
            target,
            font,
            surface.layout,
            column,
            row,
            change.cell,
            surface.cursor == Some((column, row)),
        )?;
        changed = true;
    }
    if let Some((row, start, end, _)) = run {
        emit_run(surface, row, start, end, &mut on_rect)?;
    }
    Ok(changed)
}

fn emit_run(
    surface: CellSurface,
    row: u32,
    start_column: u32,
    end_column: u32,
    on_rect: &mut impl FnMut(DirtyRect),
) -> Result<(), TextError> {
    let layout = surface.layout;
    let cell_width = layout.font.width() as u32;
    let cell_height = layout.font.height() as u32;
    let scale = layout.scale;
    let rect = DirtyRect {
        x: layout
            .x
            .checked_add(
                start_column
                    .saturating_mul(cell_width)
                    .saturating_mul(scale),
            )
            .ok_or(TextError::ScreenTooSmall)?,
        y: layout
            .y
            .checked_add(row.saturating_mul(cell_height).saturating_mul(scale))
            .ok_or(TextError::ScreenTooSmall)?,
        width: end_column
            .saturating_sub(start_column)
            .saturating_mul(cell_width)
            .saturating_mul(scale),
        height: cell_height.saturating_mul(scale),
    };
    on_rect(rect);
    Ok(())
}

fn rasterize_cell(
    target: &mut ScreenBuffer<'_>,
    font: &ConsoleFont,
    layout: ConsoleLayout,
    column: u32,
    row: u32,
    cell: PaintCell,
    cursor: bool,
) -> Result<(), TextError> {
    let width = font.width();
    let height = font.height();
    let scale = layout.scale as usize;
    let bpp = target.format.bytes_per_pixel();
    let pitch = target.pitch as usize;
    let left = layout.x as usize
        + (column as usize)
            .checked_mul(width)
            .and_then(|value| value.checked_mul(scale))
            .ok_or(TextError::ScreenTooSmall)?;
    let top = layout.y as usize
        + (row as usize)
            .checked_mul(height)
            .and_then(|value| value.checked_mul(scale))
            .ok_or(TextError::ScreenTooSmall)?;
    let fg = target.format.encode(cell.foreground).to_le_bytes();
    let bg = target.format.encode(cell.background).to_le_bytes();
    let underline_bits = if width >= 32 {
        u32::MAX
    } else {
        (1u32 << width) - 1
    };
    for y in 0..height {
        let bits = if cell.underline && y + 1 == height {
            underline_bits
        } else {
            font.glyph_row(cell.character, y, cell.bold)
        };
        for repeat_y in 0..scale {
            let physical_y = top
                .checked_add(y.saturating_mul(scale))
                .and_then(|value| value.checked_add(repeat_y))
                .ok_or(TextError::ScreenTooSmall)?;
            let start = physical_y
                .checked_mul(pitch)
                .and_then(|value| value.checked_add(left.checked_mul(bpp)?))
                .ok_or(TextError::ScreenTooSmall)?;
            let length = width
                .checked_mul(scale)
                .and_then(|value| value.checked_mul(bpp))
                .ok_or(TextError::ScreenTooSmall)?;
            let pixels = target
                .pixels
                .get_mut(start..start.checked_add(length).ok_or(TextError::ScreenTooSmall)?)
                .ok_or(TextError::ScreenTooSmall)?;
            for x in 0..width {
                let color = if bits & (1u32 << (width - 1 - x)) != 0 {
                    &fg[..bpp]
                } else {
                    &bg[..bpp]
                };
                let base = x
                    .checked_mul(scale)
                    .and_then(|v| v.checked_mul(bpp))
                    .unwrap_or(0);
                for repeat_x in 0..scale {
                    let offset = base.saturating_add(repeat_x.saturating_mul(bpp));
                    if let Some(pixel) = pixels.get_mut(offset..offset.saturating_add(bpp)) {
                        pixel.copy_from_slice(color);
                    }
                }
            }
        }
    }
    if cursor {
        let physical_width = width.checked_mul(scale).ok_or(TextError::ScreenTooSmall)?;
        let physical_height = height.checked_mul(scale).ok_or(TextError::ScreenTooSmall)?;
        xor_pixels(target, left, top, physical_width, physical_height)?;
    }
    Ok(())
}

fn xor_pixels(
    target: &mut ScreenBuffer<'_>,
    left: usize,
    top: usize,
    width: usize,
    height: usize,
) -> Result<(), TextError> {
    let bpp = target.format.bytes_per_pixel();
    let pitch = target.pitch as usize;
    let mask = match target.format {
        super::pixel::PixelFormat::Rgb888 => 0x00ff_ffff,
        super::pixel::PixelFormat::Rgb565 => 0xffff,
        super::pixel::PixelFormat::Indexed8 => 0xff,
    };
    let value = match bpp {
        4 => [mask as u8, (mask >> 8) as u8, (mask >> 16) as u8, 0],
        2 => [(mask & 0xff) as u8, ((mask >> 8) & 0xff) as u8, 0, 0],
        _ => [mask as u8, 0, 0, 0],
    };
    let xor_bytes = if bpp >= 3 { 3 } else { bpp };
    for y in top..top.saturating_add(height) {
        for x in left..left.saturating_add(width) {
            let offset = y
                .checked_mul(pitch)
                .and_then(|value| value.checked_add(x.checked_mul(bpp)?))
                .ok_or(TextError::ScreenTooSmall)?;
            let Some(pixel) = target
                .pixels
                .get_mut(offset..offset.checked_add(bpp).ok_or(TextError::ScreenTooSmall)?)
            else {
                return Err(TextError::ScreenTooSmall);
            };
            for (slot, mask_byte) in pixel.iter_mut().zip(value.iter()).take(xor_bytes) {
                *slot ^= *mask_byte;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "cell_ut.rs"]
mod tests;
