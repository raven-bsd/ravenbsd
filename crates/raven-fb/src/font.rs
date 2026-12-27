// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native bitmap console fonts embedded in the early HDMI console.
//!
//! The glyph data is converted at build time from unmodified upstream Terminus Font
//! 4.49.1 BDF files (`ter-u12n/b`, `ter-u16n/b`, `ter-u20n/b`, `ter-u24n/b` and
//! `ter-u32n/b`) vendored under `crates/raven-fb/terminus/`. Terminus is Copyright
//! (C) 2020 Dimitar Toshkov Zhekov, with Reserved Font Name "Terminus Font", and is
//! licensed under the SIL Open Font License 1.1; the full licence, copyright notice
//! and archive provenance are preserved in `terminus/OFL.TXT` and
//! `terminus/PROVENANCE.md`. No upstream GPL build utility, FreeType, TTF rasteriser
//! or runtime BDF parser is used.
//!
//! `crates/raven-fb/fontgen/mod.rs` converts every selected BDF row-by-row into
//! row-aligned bitmap tables in `OUT_DIR`, with one shared sorted Unicode lookup
//! table and separate regular/bold faces. The tables are embedded statically in the
//! crate and in the Pi 4 kernel raw include, so runtime glyph lookup is allocation
//! free. Bitmap rows map one native raster pixel to one framebuffer pixel; the
//! renderer never anti-aliases, blends or scales glyph bitmaps.
//!
//! The renderer consumes the font-agnostic [`ConsoleFont`]/[`BitmapFont`] interface
//! rather than a fixed 8x16 table. A small set of procedural fallbacks fills the
//! missing box-drawing/block-element glyphs and the fixed-cell UI icons used by
//! Raven Setup, rtop and the Powerline prompt; everything else falls back to the
//! consistent `?` replacement glyph.

/// Width of the default console cell in pixels (native Terminus 8x16).
pub const FONT_WIDTH: usize = 8;
/// Height of the default console cell in pixels (native Terminus 8x16).
pub const FONT_HEIGHT: usize = 16;
/// First printable ASCII byte.
pub const FIRST_ASCII: u8 = 0x20;
/// Last printable ASCII byte.
pub const LAST_ASCII: u8 = 0x7e;
/// Replacement byte for non-printable/non-ASCII byte lookups.
pub const REPLACEMENT: u8 = b'?';

/// One monochrome glyph view: row-aligned bytes, MSB first within each row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glyph {
    /// Cell width in pixels.
    pub width: u8,
    /// Cell height in pixels.
    pub height: u8,
    /// Row-major bitmap; each row occupies `ceil(width / 8)` bytes.
    pub data: &'static [u8],
}

impl Glyph {
    /// Bytes per bitmap row.
    #[must_use]
    pub fn row_bytes(&self) -> usize {
        usize::from(self.width).div_ceil(8)
    }

    /// Width-bit row mask with the leftmost pixel in the highest used bit.
    #[must_use]
    pub fn row_bits(&self, row: usize) -> u32 {
        let row_bytes = self.row_bytes();
        let width = usize::from(self.width);
        if row >= usize::from(self.height) || width == 0 || row_bytes == 0 {
            return 0;
        }
        let start = row.saturating_mul(row_bytes);
        let Some(bytes) = self.data.get(start..start.saturating_add(row_bytes)) else {
            return 0;
        };
        let mut bits = 0u32;
        for &byte in bytes {
            bits = (bits << 8) | u32::from(byte);
        }
        let padding = row_bytes.saturating_mul(8).saturating_sub(width);
        (bits >> padding) & width_mask(width)
    }
}

/// One embedded native bitmap face (regular or bold).
#[derive(Clone, Copy)]
pub struct BitmapFont {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) ascent: u16,
    pub(crate) descent: u16,
    pub(crate) row_bytes: usize,
    pub(crate) glyph_bytes: usize,
    pub(crate) codepoints: &'static [u32],
    pub(crate) glyphs: &'static [u8],
}

impl core::fmt::Debug for BitmapFont {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("BitmapFont")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("ascent", &self.ascent)
            .field("descent", &self.descent)
            .field("glyphs", &self.codepoints.len())
            .field("bytes", &self.glyphs.len())
            .finish()
    }
}

impl PartialEq for BitmapFont {
    fn eq(&self, other: &Self) -> bool {
        core::ptr::eq(self.glyphs.as_ptr(), other.glyphs.as_ptr())
            && self.width == other.width
            && self.height == other.height
            && self.glyphs.len() == other.glyphs.len()
    }
}

impl Eq for BitmapFont {}

impl BitmapFont {
    /// Cell width in pixels.
    #[must_use]
    pub const fn width(&self) -> usize {
        self.width as usize
    }

    /// Cell height in pixels.
    #[must_use]
    pub const fn height(&self) -> usize {
        self.height as usize
    }

    /// Baseline ascent in pixels.
    #[must_use]
    pub const fn ascent(&self) -> usize {
        self.ascent as usize
    }

    /// Descent below the baseline in pixels.
    #[must_use]
    pub const fn descent(&self) -> usize {
        self.descent as usize
    }

    /// Bytes per bitmap row.
    #[must_use]
    pub const fn row_bytes(&self) -> usize {
        self.row_bytes
    }

    /// Total bytes per glyph bitmap.
    #[must_use]
    pub const fn glyph_bytes(&self) -> usize {
        self.glyph_bytes
    }

    /// Number of native Unicode glyphs in this face.
    #[must_use]
    pub fn glyph_count(&self) -> usize {
        self.codepoints.len()
    }

    /// Return the native glyph index for `character`, using a sorted Unicode lookup.
    pub fn glyph_index(&self, character: char) -> Option<usize> {
        self.codepoints.binary_search(&u32::from(character)).ok()
    }

    /// Whether the native face contains `character` before procedural fallbacks.
    #[must_use]
    pub fn has_native(&self, character: char) -> bool {
        self.glyph_index(character).is_some()
    }

    /// Native glyph view for `character`, without procedural fallbacks.
    pub fn native_glyph(&self, character: char) -> Option<Glyph> {
        let index = self.glyph_index(character)?;
        let start = index.checked_mul(self.glyph_bytes)?;
        let data = self
            .glyphs
            .get(start..start.checked_add(self.glyph_bytes)?)?;
        Some(Glyph {
            width: u8::try_from(self.width).unwrap_or(u8::MAX),
            height: u8::try_from(self.height).unwrap_or(u8::MAX),
            data,
        })
    }

    /// Native row bits for `character`, or `None` when absent/out of range.
    pub fn native_row(&self, character: char, row: usize) -> Option<u32> {
        let index = self.glyph_index(character)?;
        let width = usize::from(self.width);
        if row >= usize::from(self.height) || width == 0 {
            return None;
        }
        let start = index
            .checked_mul(self.glyph_bytes)?
            .checked_add(row.checked_mul(self.row_bytes)?)?;
        let bytes = self.glyphs.get(start..start.checked_add(self.row_bytes)?)?;
        let mut bits = 0u32;
        for &byte in bytes {
            bits = (bits << 8) | u32::from(byte);
        }
        let padding = self.row_bytes.saturating_mul(8).saturating_sub(width);
        Some((bits >> padding) & width_mask(width))
    }

    /// Renderer row bits: native BDF pixels first, then procedural fallbacks, then `?`.
    #[must_use]
    pub fn glyph_row(&self, character: char, row: usize) -> u32 {
        if row >= usize::from(self.height) {
            return 0;
        }
        if let Some(bits) = self.native_row(character, row) {
            return bits;
        }
        if let Some(bits) = procedural_row(self, character, row) {
            return bits;
        }
        self.native_row('?', row).unwrap_or(0)
    }
}

/// A complete regular + bold console font with shared cell geometry.
#[derive(Clone, Copy)]
pub struct ConsoleFont {
    pub(crate) regular: &'static BitmapFont,
    pub(crate) bold: &'static BitmapFont,
}

impl core::fmt::Debug for ConsoleFont {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ConsoleFont")
            .field("width", &self.width())
            .field("height", &self.height())
            .field("regular", self.regular)
            .field("bold", self.bold)
            .finish()
    }
}

impl PartialEq for ConsoleFont {
    fn eq(&self, other: &Self) -> bool {
        core::ptr::eq(self.regular, other.regular) && core::ptr::eq(self.bold, other.bold)
    }
}

impl Eq for ConsoleFont {}

impl ConsoleFont {
    /// Cell width in pixels.
    #[must_use]
    pub fn width(&self) -> usize {
        self.regular.width()
    }

    /// Cell height in pixels.
    #[must_use]
    pub fn height(&self) -> usize {
        self.regular.height()
    }

    /// Baseline ascent in pixels.
    #[must_use]
    pub fn ascent(&self) -> usize {
        self.regular.ascent()
    }

    /// Descent below the baseline in pixels.
    #[must_use]
    pub fn descent(&self) -> usize {
        self.regular.descent()
    }

    /// Regular face.
    #[must_use]
    pub const fn regular(&self) -> &'static BitmapFont {
        self.regular
    }

    /// Bold face.
    #[must_use]
    pub const fn bold(&self) -> &'static BitmapFont {
        self.bold
    }

    /// Face selected by the ANSI bold attribute.
    #[must_use]
    pub const fn face(&self, bold: bool) -> &'static BitmapFont {
        if bold { self.bold } else { self.regular }
    }

    /// Width-bit row mask for `character`, including procedural fallbacks.
    #[must_use]
    pub fn glyph_row(&self, character: char, row: usize, bold: bool) -> u32 {
        self.face(bold).glyph_row(character, row)
    }

    /// Whether `character` renders without the replacement glyph.
    #[must_use]
    pub fn has_glyph(&self, character: char) -> bool {
        self.regular.has_native(character)
            || self.bold.has_native(character)
            || has_procedural(character)
            || character == '?'
    }

    /// Native glyph view from the regular face (before procedural fallbacks).
    #[must_use]
    pub fn native_glyph(&self, character: char) -> Option<Glyph> {
        self.regular.native_glyph(character)
    }

    /// Native glyph view from the bold face (before procedural fallbacks).
    #[must_use]
    pub fn native_bold_glyph(&self, character: char) -> Option<Glyph> {
        self.bold.native_glyph(character)
    }
}

mod generated {
    include!(concat!(env!("OUT_DIR"), "/terminus_tables.rs"));
}

/// Default native strike for standalone `TextConsole::new` and byte-oriented callers.
static DEFAULT_FONT: ConsoleFont = ConsoleFont {
    regular: &generated::FONT_U16N,
    bold: &generated::FONT_U16B,
};

/// Return the default native 8x16 Terminus console font.
#[must_use]
pub fn default_font() -> &'static ConsoleFont {
    &DEFAULT_FONT
}

/// Return every selected native strike, ordered from smallest to largest.
#[must_use]
pub fn fonts() -> &'static [ConsoleFont] {
    &generated::FONTS
}

/// Select the native strike for a display height without any runtime configuration.
///
/// The selected strikes are 6x12 for small displays, 8x16 for ~800x600, 10x20 for
/// 1280x720 and similar, 12x24 for 1920x1080 and similar, and 16x32 for UHD-class
/// displays. All strikes use native 1:1 pixels; no strike is stretched.
#[must_use]
pub fn font_for_display_height(height: u32) -> &'static ConsoleFont {
    let fonts = fonts();
    let index = if height >= 1600 {
        4
    } else if height >= 1000 {
        3
    } else if height >= 700 {
        2
    } else if height >= 500 {
        1
    } else {
        0
    };
    fonts.get(index).unwrap_or(&DEFAULT_FONT)
}

/// Return the byte-oriented default glyph for `character`.
///
/// Bytes outside printable ASCII use the consistent `?` replacement glyph.
#[must_use]
pub fn glyph(character: u8) -> Glyph {
    let character = if (FIRST_ASCII..=LAST_ASCII).contains(&character) {
        character
    } else {
        REPLACEMENT
    };
    let character = char::from(character);
    default_font().native_glyph(character).unwrap_or(Glyph {
        width: FONT_WIDTH as u8,
        height: FONT_HEIGHT as u8,
        data: &BLANK,
    })
}

/// Compatibility row helper for the default native 8x16 font.
#[must_use]
pub fn glyph_row(character: char, row: usize) -> u32 {
    default_font().glyph_row(character, row, false)
}

const BLANK: [u8; FONT_HEIGHT] = [0; FONT_HEIGHT];

fn width_mask(width: usize) -> u32 {
    if width == 0 {
        0
    } else if width >= 32 {
        u32::MAX
    } else {
        (1u32 << width) - 1
    }
}

fn set_pixel(mask: &mut u32, width: usize, x: usize) {
    if width > 0 && width <= 32 && x < width {
        *mask |= 1u32 << (width - 1 - x);
    }
}

fn has_procedural(character: char) -> bool {
    matches!(
        character,
        '\u{2504}'..='\u{2507}'
            | '\u{254c}'..='\u{254f}'
            | '\u{2594}' | '\u{2595}'
            | '\u{25a3}'
            | '\u{25b8}'
            | '\u{25be}'
            | '\u{2610}'..='\u{2612}'
            | '\u{2699}'
            | '\u{e0b0}'
            | '\u{e0b2}'
    )
}

fn dash_segment(row: usize, total: usize, dashes: usize) -> bool {
    if total == 0 || dashes == 0 || row >= total {
        return false;
    }
    let gaps = dashes.saturating_sub(1);
    let available = total.saturating_sub(gaps);
    if available < dashes {
        return true;
    }
    let base = available / dashes;
    let extra = available % dashes;
    let mut start = 0usize;
    for index in 0..dashes {
        let length = base + usize::from(index < extra);
        let end = start.saturating_add(length);
        if row >= start && row < end {
            return true;
        }
        start = end.saturating_add(1);
    }
    false
}

fn box_dash_row(font: &BitmapFont, character: char, row: usize) -> Option<u32> {
    let (light, heavy, vertical, dashes) = match character {
        '\u{2504}' => ('─', '━', false, 3),
        '\u{2505}' => ('─', '━', false, 3),
        '\u{2506}' => ('│', '┃', true, 3),
        '\u{2507}' => ('│', '┃', true, 3),
        '\u{254c}' => ('─', '━', false, 2),
        '\u{254d}' => ('─', '━', false, 2),
        '\u{254e}' => ('│', '┃', true, 2),
        '\u{254f}' => ('│', '┃', true, 2),
        _ => return None,
    };
    let is_heavy = matches!(character, '\u{2505}' | '\u{2507}' | '\u{254d}' | '\u{254f}');
    let width = font.width();
    let height = font.height();
    if vertical {
        if !dash_segment(row, height, dashes) {
            return Some(0);
        }
        let probe = if is_heavy { heavy } else { light };
        let mask = font.native_row(probe, 0)?;
        Some(mask)
    } else {
        let probe = if is_heavy { heavy } else { light };
        let base = font.native_row(probe, row)?;
        if base == 0 {
            return Some(0);
        }
        let mut mask = 0u32;
        for x in 0..width {
            if dash_segment(x, width, dashes) {
                set_pixel(&mut mask, width, x);
            }
        }
        Some(mask & base)
    }
}

fn box_side(width: usize, height: usize) -> (usize, usize, usize) {
    let side = width
        .saturating_sub(2)
        .min(height / 2)
        .max(3)
        .min(width)
        .min(height);
    ((width - side) / 2, (height - side) / 2, side)
}

fn inside_icon_box(x: usize, y: usize, x0: usize, y0: usize, side: usize) -> bool {
    x >= x0 && x < x0.saturating_add(side) && y >= y0 && y < y0.saturating_add(side)
}

fn icon_border(local_x: usize, local_y: usize, side: usize) -> bool {
    local_x == 0 || local_y == 0 || local_x + 1 == side || local_y + 1 == side
}

fn line_pixel(
    x: usize,
    y: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    thickness: usize,
) -> bool {
    let (mut ax0, mut ay0, mut ax1, mut ay1) = (x0, y0, x1, y1);
    if ay0 > ay1 {
        core::mem::swap(&mut ax0, &mut ax1);
        core::mem::swap(&mut ay0, &mut ay1);
    }
    if y < ay0 || y > ay1 {
        return false;
    }
    if ay0 == ay1 {
        return y == ay0 && x >= ax0.min(ax1) && x <= ax0.max(ax1);
    }
    let dx = ax1 as i32 - ax0 as i32;
    let dy = ay1 as i32 - ay0 as i32;
    let numerator = dx * (y as i32 - ay0 as i32);
    let px = ax0 as i32 + numerator / dy;
    (x as i32 - px).abs() < thickness as i32
}

fn checkmark_pixel(local_x: usize, local_y: usize, side: usize) -> bool {
    if side < 5 || icon_border(local_x, local_y, side) {
        return false;
    }
    let inner = side - 2;
    let x = local_x - 1;
    let y = local_y - 1;
    let p1 = (inner / 5, inner * 3 / 5);
    let p2 = (inner * 2 / 5, inner * 4 / 5);
    let p3 = (inner * 4 / 5, inner / 5);
    let thickness = (side / 14).max(1);
    line_pixel(x, y, p1.0, p1.1, p2.0, p2.1, thickness)
        || line_pixel(x, y, p2.0, p2.1, p3.0, p3.1, thickness)
}

fn cross_pixel(local_x: usize, local_y: usize, side: usize) -> bool {
    if side < 5 || icon_border(local_x, local_y, side) {
        return false;
    }
    let inner = side - 2;
    let x = local_x - 1;
    let y = local_y - 1;
    let thickness = (side / 14).max(1);
    line_pixel(x, y, 1, 1, inner - 2, inner - 2, thickness)
        || line_pixel(x, y, inner - 2, 1, 1, inner - 2, thickness)
}

fn right_triangle_pixel(x: usize, row: usize, width: usize, height: usize) -> bool {
    let tri_height = ((height / 3) | 1).clamp(3, height.max(3));
    if tri_height > height {
        return false;
    }
    let top = (height - tri_height) / 2;
    if row < top || row >= top + tri_height {
        return false;
    }
    let tri_width = (width * 3 / 4).max(2).min(width);
    let x0 = (width - tri_width) / 2;
    let distance = row - top;
    let level = distance.min(tri_height - 1 - distance);
    let fill = ((level + 1) * 2 * tri_width / (tri_height + 1)).clamp(1, tri_width);
    x >= x0 && x < x0 + fill
}

fn down_triangle_pixel(x: usize, row: usize, width: usize, height: usize) -> bool {
    let tri_height = ((height / 3) | 1).clamp(3, height.max(3));
    if tri_height > height {
        return false;
    }
    let top = (height - tri_height) / 2;
    if row < top || row >= top + tri_height {
        return false;
    }
    let tri_width = (width * 3 / 4).max(2).min(width);
    let distance = row - top;
    let fill = ((tri_height - distance) * tri_width / tri_height).clamp(1, tri_width);
    let x0 = (width - fill) / 2;
    x >= x0 && x < x0 + fill
}

fn gear_pixel(x: usize, row: usize, width: usize, height: usize) -> bool {
    let side = width.saturating_sub(1).min(height).max(5).min(width);
    let side = side.min(height);
    let x0 = (width - side) / 2;
    let y0 = (height - side) / 2;
    if !inside_icon_box(x, row, x0, y0, side) {
        return false;
    }
    let radius = side.saturating_sub(1) as i32;
    let center = radius;
    let dx = 2 * (x - x0) as i32 - center;
    let dy = 2 * (row - y0) as i32 - center;
    let distance = dx * dx + dy * dy;
    let hub = (radius * 22 / 100).max(1);
    if distance < hub * hub {
        return false;
    }
    let ring_inner = (radius * 55 / 100).max(1);
    let ring_outer = (radius * 82 / 100).max(ring_inner);
    if distance >= ring_inner * ring_inner && distance <= ring_outer * ring_outer {
        return true;
    }
    if distance < ring_inner * ring_inner || distance > radius * radius {
        return false;
    }
    let ax = dx.abs();
    let ay = dy.abs();
    let cardinal = ax * 4 <= ay.max(1) || ay * 4 <= ax.max(1);
    let diagonal = (ax - ay).abs() * 5 <= ax + ay;
    cardinal || diagonal
}

fn procedural_row(font: &BitmapFont, character: char, row: usize) -> Option<u32> {
    let width = font.width();
    let height = font.height();
    if width == 0 || height == 0 || row >= height {
        return None;
    }
    if let Some(mask) = box_dash_row(font, character, row) {
        return Some(mask);
    }
    match character {
        '\u{2594}' => {
            let rows = (height / 8).max(1);
            Some(if row < rows { width_mask(width) } else { 0 })
        }
        '\u{2595}' => {
            let columns = (width / 8).max(1).min(width);
            Some(width_mask(columns))
        }
        '\u{25a3}' | '\u{2610}' | '\u{2611}' | '\u{2612}' => {
            let (x0, y0, side) = box_side(width, height);
            let mut mask = 0u32;
            if row < y0 || row >= y0 + side {
                return Some(0);
            }
            for x in x0..x0 + side {
                let local_x = x - x0;
                let local_y = row - y0;
                let border = icon_border(local_x, local_y, side);
                let ink = match character {
                    '\u{2610}' => border,
                    '\u{2611}' => border || checkmark_pixel(local_x, local_y, side),
                    '\u{2612}' => border || cross_pixel(local_x, local_y, side),
                    '\u{25a3}' => {
                        if border {
                            true
                        } else {
                            let inner = (side / 3).max(1);
                            let start = (side - inner) / 2;
                            local_x >= start
                                && local_x < start + inner
                                && local_y >= start
                                && local_y < start + inner
                        }
                    }
                    _ => false,
                };
                if ink {
                    set_pixel(&mut mask, width, x);
                }
            }
            Some(mask)
        }
        '\u{25b8}' => {
            let mut mask = 0u32;
            for x in 0..width {
                if right_triangle_pixel(x, row, width, height) {
                    set_pixel(&mut mask, width, x);
                }
            }
            Some(mask)
        }
        '\u{25be}' => {
            let mut mask = 0u32;
            for x in 0..width {
                if down_triangle_pixel(x, row, width, height) {
                    set_pixel(&mut mask, width, x);
                }
            }
            Some(mask)
        }
        '\u{2699}' => {
            let mut mask = 0u32;
            for x in 0..width {
                if gear_pixel(x, row, width, height) {
                    set_pixel(&mut mask, width, x);
                }
            }
            Some(mask)
        }
        '\u{e0b0}' | '\u{e0b2}' => {
            let level = row.min(height - 1 - row);
            let fill = ((level + 1) * 2 * width / height).clamp(1, width);
            let mask = if character == '\u{e0b0}' {
                width_mask(fill) << (width - fill)
            } else {
                width_mask(fill)
            };
            Some(mask)
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "font_ut.rs"]
mod tests;
