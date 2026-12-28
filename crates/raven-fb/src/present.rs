// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native-pixel console geometry and optional pixel presentation helpers.
//!
//! `ConsoleLayout::new` selects a native Terminus strike for the physical display geometry,
//! fits the largest whole-cell grid and centers it in the framebuffer. The normal console is
//! cell-authoritative and rasterises changed cells through bounded scanline staging.
//!
//! The generic `present` functions remain as pixel blitters for callers that already own a
//! logical pixel image. No full-screen software pixel buffer is allocated by the kernel console.

use super::font::{ConsoleFont, fonts};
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

/// Console appearance preference, independent of the display transport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontPreference {
    /// Normal grid with a physical readability floor when size is credible.
    #[default]
    Automatic,
    /// One native strike smaller than normal.
    Compact,
    /// Optimize for text density using the framebuffer alone.
    Normal,
    /// One native strike larger than normal, preserving 80x25 where possible.
    Large,
    /// Exact native pixel dimensions, overriding the grid preference.
    Explicit(usize, usize),
}

impl FontPreference {
    /// Parse an administrator's `console_font` value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" | "automatic" => Some(Self::Automatic),
            "compact" => Some(Self::Compact),
            "normal" => Some(Self::Normal),
            "large" => Some(Self::Large),
            _ => {
                let (w, h) = value.split_once('x')?;
                let size = (w.parse().ok()?, h.parse().ok()?);
                fonts()
                    .iter()
                    .any(|f| (f.width(), f.height()) == size)
                    .then_some(Self::Explicit(size.0, size.1))
            }
        }
    }
}

// Reject implausible density (outside 35–600 dpi) or pixel pitches that
// disagree by more than 10%. Convert inches to tenths of a millimetre.
fn reliable_size(width: u32, height: u32, (w, h): (u32, u32)) -> bool {
    let plausible = |px: u32, mm: u32| {
        let mm = u64::from(mm);
        mm > 0 && (350 * mm..=6000 * mm).contains(&(254 * u64::from(px)))
    };
    let a = u64::from(width) * u64::from(h);
    let b = u64::from(height) * u64::from(w);
    plausible(width, w) && plausible(height, h) && a.abs_diff(b) <= a.max(b) / 10
}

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
    /// Within the early storage limits, only a partial cell remains unused.
    /// An odd remainder leaves one extra pixel on the right or bottom.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Option<Self> {
        Self::select(width, height, None, FontPreference::Automatic)
    }

    /// Rank complete native grids. A row is worth about three columns at
    /// the preferred aspect (110 columns by 35 rows). Break ties upward.
    pub fn select(
        width: u32,
        height: u32,
        mm: Option<(u32, u32)>,
        preference: FontPreference,
    ) -> Option<Self> {
        let candidates = || {
            fonts()
                .iter()
                .filter_map(|font| Self::fit(width, height, font))
        };
        if let FontPreference::Explicit(w, h) = preference
            && let Some(l) = candidates().find(|l| (l.font.width(), l.font.height()) == (w, h))
        {
            return Some(l);
        }
        let physical = mm.filter(|&size| {
            matches!(
                preference,
                FontPreference::Automatic | FontPreference::Explicit(..)
            ) && reliable_size(width, height, size)
        });
        let best = candidates().min_by_key(|l| {
            let (cols, rows) = (l.columns(), l.rows());
            let deficit = 80u32.saturating_sub(cols) + 3 * 25u32.saturating_sub(rows);
            // Compare cell height against 4 mm without rounding DPI or scaling.
            let shortfall = physical.map_or(0, |(_, h)| {
                (4 * u64::from(height)).saturating_sub(l.font.height() as u64 * u64::from(h))
            });
            let distance =
                cols.abs_diff(cols.clamp(100, 120)) + 3 * rows.abs_diff(rows.clamp(30, 40));
            (
                deficit,
                shortfall,
                distance,
                core::cmp::Reverse(l.font.height()),
            )
        })?;
        let adjacent = match preference {
            FontPreference::Compact => candidates().rfind(|l| l.font.height() < best.font.height()),
            FontPreference::Large => candidates().find(|l| {
                l.font.height() > best.font.height() && l.columns() >= 80 && l.rows() >= 25
            }),
            _ => None,
        };
        Some(adjacent.unwrap_or(best))
    }

    /// BSD window size: rows, columns, usable pixel width and height.
    pub fn winsize(self) -> [u16; 4] {
        [self.rows(), self.columns(), self.width, self.height]
            .map(|n| u16::try_from(n).unwrap_or(u16::MAX))
    }

    fn fit(width: u32, height: u32, font: &'static ConsoleFont) -> Option<Self> {
        let cell_width = u32::try_from(font.width()).ok()?;
        let cell_height = u32::try_from(font.height()).ok()?;
        let columns = width.min(MAX_WIDTH).checked_div(cell_width)?;
        let rows = height.min(MAX_HEIGHT).checked_div(cell_height)?;
        let cells = usize::try_from(columns)
            .ok()?
            .checked_mul(usize::try_from(rows).ok()?)?;
        if cells == 0 || cells > MAX_CELLS {
            return None;
        }
        let logical_width = columns * cell_width;
        let logical_height = rows * cell_height;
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
