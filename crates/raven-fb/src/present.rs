// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native-pixel console geometry and optional pixel presentation helpers.
//!
//! `ConsoleLayout::new` selects a native Terminus strike for the physical display geometry,
//! applies the default 5% safe area on each edge for physical HDMI overscan tolerance, uses the
//! largest whole-cell native grid inside it, and centers the result. The normal console is
//! cell-authoritative and rasterises changed cells through bounded scanline staging.
//!
//! The generic `present` functions remain as pixel blitters for callers that already own a
//! logical pixel image. No full-screen software pixel buffer is allocated by the kernel console.

use super::font::{ConsoleFont, font_for_display_height};
use super::text::{DirtyRows, ScreenBuffer, TextError};

/// Maximum logical width of the early console layout.
///
/// Full-screen software pixel buffers have been eliminated, so the old 1920x1080 pixel-buffer
/// cap is replaced by this 4K cell-grid bound. Larger physical displays receive a centered
/// native grid within the bound rather than an unbounded early cell allocation.
pub const MAX_WIDTH: u32 = 3840;
/// Maximum logical height of the early console layout.
pub const MAX_HEIGHT: u32 = 2160;
/// Maximum cells per screen supported by the bounded early cell storage.
pub const MAX_CELLS: usize = 32_768;
/// Maximum bytes for one bounded text-row staging band (32 bpp and the tallest 32-pixel strike).
pub const MAX_SCRATCH_BYTES: usize = (MAX_WIDTH as usize) * 4 * 32;

/// Logical text area and its placement in physical scanout pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConsoleLayout {
    /// Logical width in pixels, a whole number of font cells.
    pub width: u32,
    /// Logical height in pixels, a whole number of font cells.
    pub height: u32,
    /// Exact integer pixel replication; normal native layouts use `1`.
    pub scale: u32,
    /// Left edge in scanout pixels.
    pub x: u32,
    /// Top edge in scanout pixels.
    pub y: u32,
    /// Native Terminus strike selected for this display.
    pub font: &'static ConsoleFont,
}

impl ConsoleLayout {
    /// Select the native strike and the maximum whole-cell grid for the display.
    ///
    /// Normal layouts use native 1:1 pixels (`scale == 1`) inside the default 5% safe area:
    /// 8x16 at 1024x600 produces 115x33 at origin 52,36; 12x24 at 1920x1080 produces 144x40 at
    /// origin 96,60; 16x32 at 3840x2160 produces 216x60 at origin 192,120. The grid is bounded by
    /// [`MAX_WIDTH`], [`MAX_HEIGHT`] and [`MAX_CELLS`] for bounded early static cell storage.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let font = font_for_display_height(width.min(height));
        let cell_width = u32::try_from(font.width()).ok()?;
        let cell_height = u32::try_from(font.height()).ok()?;
        if cell_width == 0 || cell_height == 0 {
            return None;
        }
        let safe_width = width.checked_sub(width.div_ceil(20).checked_mul(2)?)?;
        let safe_height = height.checked_sub(height.div_ceil(20).checked_mul(2)?)?;
        let logical_width = (safe_width.min(MAX_WIDTH) / cell_width) * cell_width;
        let logical_height = (safe_height.min(MAX_HEIGHT) / cell_height) * cell_height;
        if logical_width == 0 || logical_height == 0 {
            return None;
        }
        let columns = logical_width / cell_width;
        let rows = logical_height / cell_height;
        let cells = usize::try_from(columns)
            .ok()?
            .checked_mul(usize::try_from(rows).ok()?)?;
        if cells == 0 || cells > MAX_CELLS {
            return None;
        }
        Some(Self {
            width: logical_width,
            height: logical_height,
            scale: 1,
            x: (width - logical_width) / 2,
            y: (height - logical_height) / 2,
            font,
        })
    }

    /// Columns exposed to the shell PTY.
    #[must_use]
    pub fn columns(self) -> u32 {
        let width = u32::try_from(self.font.width()).unwrap_or(0);
        self.width.checked_div(width).unwrap_or(0)
    }

    /// Rows exposed to the shell PTY.
    #[must_use]
    pub fn rows(self) -> u32 {
        let height = u32::try_from(self.font.height()).unwrap_or(0);
        self.height.checked_div(height).unwrap_or(0)
    }
}

/// Copy changed, completed software pixels to scanout and return the physical rows modified.
///
/// The caller accumulates dirty rows while a synchronized update is open. It must not call this
/// function until that update ends, even when the stream is split over arbitrary transport writes.
pub fn present(
    source: &ScreenBuffer<'_>,
    scanout: &mut ScreenBuffer<'_>,
    layout: ConsoleLayout,
    dirty: DirtyRows,
) -> Result<Option<DirtyRows>, TextError> {
    let bpp = source.format.bytes_per_pixel();
    if source.format != scanout.format
        || source.width != layout.width
        || source.height != layout.height
        || layout.scale == 0
        || layout
            .width
            .checked_mul(layout.scale)
            .and_then(|w| layout.x.checked_add(w))
            .is_none_or(|x| x > scanout.width)
        || layout
            .height
            .checked_mul(layout.scale)
            .and_then(|h| layout.y.checked_add(h))
            .is_none_or(|y| y > scanout.height)
        || u64::from(source.pitch) < u64::from(source.width) * bpp as u64
        || u64::from(scanout.pitch) < u64::from(scanout.width) * bpp as u64
        || u64::from(source.pitch) * u64::from(source.height) > source.pixels.len() as u64
        || u64::from(scanout.pitch) * u64::from(scanout.height) > scanout.pixels.len() as u64
    {
        return Err(TextError::ScreenTooSmall);
    }
    let mut changed: Option<DirtyRows> = None;
    for y in dirty.first..=dirty.last.min(source.height.saturating_sub(1)) {
        let start = y as usize * source.pitch as usize;
        let row = source
            .pixels
            .get(start..start + source.width as usize * bpp)
            .ok_or(TextError::ScreenTooSmall)?;
        for repeat_y in 0..layout.scale {
            let physical_y = layout.y + y * layout.scale + repeat_y;
            let start = physical_y as usize * scanout.pitch as usize + layout.x as usize * bpp;
            let dst = scanout
                .pixels
                .get_mut(start..start + layout.width as usize * layout.scale as usize * bpp)
                .ok_or(TextError::ScreenTooSmall)?;
            let mut row_changed = false;
            for (pixel, block) in row
                .chunks_exact(bpp)
                .zip(dst.chunks_exact_mut(bpp * layout.scale as usize))
            {
                for target in block.chunks_exact_mut(bpp) {
                    if target != pixel {
                        target.copy_from_slice(pixel);
                        row_changed = true;
                    }
                }
            }
            if row_changed {
                match &mut changed {
                    Some(rows) => rows.last = physical_y,
                    None => {
                        changed = Some(DirtyRows {
                            first: physical_y,
                            last: physical_y,
                        })
                    }
                }
            }
        }
    }
    Ok(changed)
}

/// Physical rectangle modified by a presentation (exclusive right/bottom edges).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyRect {
    /// Left pixel.
    pub x: u32,
    /// Top pixel.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

#[cfg(test)]
#[path = "present_ut.rs"]
mod tests;
