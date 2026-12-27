// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Inset, native-pixel console presentation.
//!
//! Like NetBSD rasops' software/hardware buffer split, the terminal renders into ordinary RAM.
//! Only completed pixels are copied to scanout: erasing and repainting a glyph never exposes
//! the intermediate blank cell. Centering follows the BSD framebuffer console margin model.
//! The 5% safe area additionally protects the console from displays that crop HDMI edges.
//!
//! `ConsoleLayout::new` selects a native Terminus strike for the physical display geometry and
//! places its full cells 1:1 inside that safe area. No synthetic stretching or fractional scaling
//! is used for the normal console layout; the generic `present` functions still support explicit
//! integer-replication layouts for callers that request them.

use super::font::{ConsoleFont, font_for_display_height};
use super::text::{DirtyRows, ScreenBuffer, TextError};

/// Maximum logical width of the early software buffer.
///
/// Covers the 1920x1080 native layout and caps larger displays to a centered native grid rather
/// than allocating a multi-megabyte 4K shadow buffer in early kernel BSS.
pub const MAX_WIDTH: u32 = 1920;
/// Maximum logical height of the software buffer.
pub const MAX_HEIGHT: u32 = 1080;
/// Storage required for the early console (32-bit pixels).
pub const BUFFER_BYTES: usize = (MAX_WIDTH * MAX_HEIGHT * 4) as usize;

/// Logical text area and its placement in physical scanout pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConsoleLayout {
    /// Software-buffer width, a whole number of font cells.
    pub width: u32,
    /// Software-buffer height, a whole number of font cells.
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
    /// Select the native strike and a cell-aligned grid inside the 5% safe area.
    ///
    /// Normal layouts always use native 1:1 pixels (`scale == 1`): 12x24 at 1920x1080,
    /// 10x20 at 1280x720, smaller native strikes on smaller displays, and 16x32 on UHD-class
    /// displays (capped to the early software-buffer extent). A complete cell is always kept and
    /// the grid is centered in the physical framebuffer.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let safe_width = width.checked_sub(width.div_ceil(20).checked_mul(2)?)?;
        let safe_height = height.checked_sub(height.div_ceil(20).checked_mul(2)?)?;
        let font = font_for_display_height(width.min(height));
        let cell_width = u32::try_from(font.width()).ok()?;
        let cell_height = u32::try_from(font.height()).ok()?;
        let logical_width = (safe_width.min(MAX_WIDTH) / cell_width) * cell_width;
        let logical_height = (safe_height.min(MAX_HEIGHT) / cell_height) * cell_height;
        if logical_width == 0 || logical_height == 0 {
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

/// Present a stable snapshot using a logical RAM copy of the last displayed image.
///
/// Unlike [`present`], this never compares pixels by reading scanout. Unchanged logical rows
/// are skipped with slice equality, then only each changed row's horizontal span is expanded.
/// `valid = false` forces the first image; subsequent calls update `previous` on success.
/// The returned rectangle bounds cache maintenance as well as writes.
///
/// Behaviour reference: FreeBSD sys/dev/vt/hw/fb/vt_fb.c::vt_fb_bitblt_text (BSD-2-Clause)
/// skips glyphs using its RAM-resident vd_drawn/fg/bg history. Raven's existing terminal owns
/// pixels, so the corresponding history here is logical pixels, before integer scaling.
pub fn present_cached(
    source: &ScreenBuffer<'_>,
    previous: &mut [u8],
    scanout: &mut ScreenBuffer<'_>,
    layout: ConsoleLayout,
    dirty: DirtyRows,
    valid: bool,
) -> Result<Option<DirtyRect>, TextError> {
    let mut changed: Option<DirtyRect> = None;
    present_cached_spans(
        source,
        previous,
        scanout,
        layout,
        dirty,
        valid,
        |rect| match &mut changed {
            None => changed = Some(rect),
            Some(bounds) => {
                let right = (bounds.x + bounds.width).max(rect.x + rect.width);
                let bottom = rect.y + rect.height;
                bounds.x = bounds.x.min(rect.x);
                bounds.width = right - bounds.x;
                bounds.height = bottom - bounds.y;
            }
        },
    )?;
    Ok(changed)
}

/// Like [`present_cached`], but report each changed horizontal run so unrelated
/// scanout cache lines do not need to be cleaned.
pub fn present_cached_spans(
    source: &ScreenBuffer<'_>,
    previous: &mut [u8],
    scanout: &mut ScreenBuffer<'_>,
    layout: ConsoleLayout,
    dirty: DirtyRows,
    valid: bool,
    mut changed: impl FnMut(DirtyRect),
) -> Result<(), TextError> {
    let bpp = source.format.bytes_per_pixel();
    let row_bytes = source.width as usize * bpp;
    if source.format != scanout.format
        || source.width == 0
        || source.height == 0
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
        || u64::from(source.pitch) < row_bytes as u64
        || u64::from(scanout.pitch) < u64::from(scanout.width) * bpp as u64
        || u64::from(source.pitch) * u64::from(source.height) > source.pixels.len() as u64
        || u64::from(source.pitch) * u64::from(source.height) > previous.len() as u64
        || u64::from(scanout.pitch) * u64::from(scanout.height) > scanout.pixels.len() as u64
    {
        return Err(TextError::ScreenTooSmall);
    }
    let scale = layout.scale as usize;
    for y in dirty.first..=dirty.last.min(source.height.saturating_sub(1)) {
        let start = y as usize * source.pitch as usize;
        let row = &source.pixels[start..start + row_bytes];
        let old = &mut previous[start..start + row_bytes];
        if valid && row == old {
            continue;
        }
        let mut first = 0;
        while first < row_bytes {
            let last = if valid {
                while first < row_bytes && row[first..first + bpp] == old[first..first + bpp] {
                    first += bpp;
                }
                if first == row_bytes {
                    break;
                }
                let mut end = first + bpp;
                while end < row_bytes && row[end..end + bpp] != old[end..end + bpp] {
                    end += bpp;
                }
                end
            } else {
                row_bytes
            };
            let x = layout.x + (first / bpp) as u32 * layout.scale;
            let physical_y = layout.y + y * layout.scale;
            let width = ((last - first) / bpp) as u32 * layout.scale;
            let start = physical_y as usize * scanout.pitch as usize + x as usize * bpp;
            let length = width as usize * bpp;
            let dst = &mut scanout.pixels[start..start + length];
            let src = &row[first..last];
            if scale == 1 {
                dst.copy_from_slice(src);
            } else {
                for (pixel, block) in src.chunks_exact(bpp).zip(dst.chunks_exact_mut(bpp * scale)) {
                    for target in block.chunks_exact_mut(bpp) {
                        target.copy_from_slice(pixel);
                    }
                }
            }
            for repeat_y in 1..scale {
                let destination = start + repeat_y * scanout.pitch as usize;
                scanout
                    .pixels
                    .copy_within(start..start + length, destination);
            }
            old[first..last].copy_from_slice(src);
            changed(DirtyRect {
                x,
                y: physical_y,
                width,
                height: layout.scale,
            });
            first = last;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "present_ut.rs"]
mod tests;
