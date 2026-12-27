// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Colour pixel encoding for the firmware display-buffer depths we support.
//!
//! The console supports the sixteen ANSI text colours. The 32-bit firmware formats are written
//! as little-endian bytes in the order the firmware was asked for (RGB), while the 16-bit and
//! 8-bit forms are modelled explicitly because the firmware may return them even when `config.txt`
//! asks for 32 bpp.

/// A logical ANSI console colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// ANSI black.
    Black,
    /// ANSI red.
    Red,
    /// ANSI green.
    Green,
    /// ANSI yellow.
    Yellow,
    /// ANSI blue.
    Blue,
    /// ANSI magenta.
    Magenta,
    /// ANSI cyan.
    Cyan,
    /// ANSI white.
    White,
    /// ANSI bright black (grey).
    BrightBlack,
    /// ANSI bright red.
    BrightRed,
    /// ANSI bright green.
    BrightGreen,
    /// ANSI bright yellow.
    BrightYellow,
    /// ANSI bright blue.
    BrightBlue,
    /// ANSI bright magenta.
    BrightMagenta,
    /// ANSI bright cyan.
    BrightCyan,
    /// ANSI bright white.
    BrightWhite,
    /// Explicit 24-bit RGB colour (ANSI 256-colour palette expansion or truecolour SGR).
    Rgb(u8, u8, u8),
}

const fn cube_level(value: u8) -> u8 {
    if value == 0 { 0 } else { 55 + value * 40 }
}

impl Color {
    /// Expand an xterm 256-colour index.
    #[must_use]
    pub const fn ansi256(index: u8) -> Self {
        if index < 16 {
            return Self::ansi((index & 7) as u16, index >= 8);
        }
        if index < 232 {
            let cube = index - 16;
            return Self::Rgb(
                cube_level(cube / 36),
                cube_level((cube % 36) / 6),
                cube_level(cube % 6),
            );
        }
        let gray = 8 + (index - 232) * 10;
        Self::Rgb(gray, gray, gray)
    }

    /// Map an ANSI 0..=7 colour index, optionally selecting the bright variant.
    #[must_use]
    pub const fn ansi(index: u16, bright: bool) -> Self {
        match (index, bright) {
            (0, false) => Self::Black,
            (1, false) => Self::Red,
            (2, false) => Self::Green,
            (3, false) => Self::Yellow,
            (4, false) => Self::Blue,
            (5, false) => Self::Magenta,
            (6, false) => Self::Cyan,
            (_, false) => Self::White,
            (0, true) => Self::BrightBlack,
            (1, true) => Self::BrightRed,
            (2, true) => Self::BrightGreen,
            (3, true) => Self::BrightYellow,
            (4, true) => Self::BrightBlue,
            (5, true) => Self::BrightMagenta,
            (6, true) => Self::BrightCyan,
            _ => Self::BrightWhite,
        }
    }

    /// Red channel (0..=255).
    #[must_use]
    pub const fn red(self) -> u8 {
        match self {
            Self::Black | Self::BrightBlack => 0x00,
            Self::Red | Self::BrightRed => 0xff,
            Self::Green | Self::BrightGreen => 0x00,
            Self::Yellow | Self::BrightYellow => 0xff,
            Self::Blue | Self::BrightBlue => 0x00,
            Self::Magenta | Self::BrightMagenta => 0xff,
            Self::Cyan | Self::BrightCyan => 0x00,
            Self::White | Self::BrightWhite => 0xff,
            Self::Rgb(red, _, _) => red,
        }
    }

    /// Green channel (0..=255).
    #[must_use]
    pub const fn green(self) -> u8 {
        match self {
            Self::Black | Self::BrightBlack => 0x00,
            Self::Red | Self::BrightRed => 0x00,
            Self::Green | Self::BrightGreen => 0xff,
            Self::Yellow | Self::BrightYellow => 0xff,
            Self::Blue | Self::BrightBlue => 0x00,
            Self::Magenta | Self::BrightMagenta => 0x00,
            Self::Cyan | Self::BrightCyan => 0xff,
            Self::White | Self::BrightWhite => 0xff,
            Self::Rgb(_, green, _) => green,
        }
    }

    /// Blue channel (0..=255).
    #[must_use]
    pub const fn blue(self) -> u8 {
        match self {
            Self::Black | Self::BrightBlack => 0x00,
            Self::Red | Self::BrightRed => 0x00,
            Self::Green | Self::BrightGreen => 0x00,
            Self::Yellow | Self::BrightYellow => 0x00,
            Self::Blue | Self::BrightBlue => 0xff,
            Self::Magenta | Self::BrightMagenta => 0xff,
            Self::Cyan | Self::BrightCyan => 0xff,
            Self::White | Self::BrightWhite => 0xff,
            Self::Rgb(_, _, blue) => blue,
        }
    }
}

/// A linear display-buffer pixel format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// 32 bits per pixel, one padding byte plus 8 bits per primary, RGB byte order.
    Rgb888,
    /// 32 bits per pixel, one padding byte plus 8 bits per primary, BGR byte order.
    Bgr888,
    /// 16 bits per pixel, 5-6-5 primaries.
    Rgb565,
    /// 8 bits per pixel, indexed by the firmware palette.
    Indexed8,
}

impl PixelFormat {
    /// Map a firmware depth to a supported format.
    #[must_use]
    pub const fn from_depth(depth: u32) -> Option<Self> {
        match depth {
            32 => Some(Self::Rgb888),
            16 => Some(Self::Rgb565),
            8 => Some(Self::Indexed8),
            _ => None,
        }
    }

    /// Map a firmware depth and pixel-order response to a supported format.
    #[must_use]
    pub const fn from_depth_order(depth: u32, pixel_order: u32) -> Option<Self> {
        match (depth, pixel_order) {
            (32, super::mailbox::PIXEL_ORDER_RGB) => Some(Self::Rgb888),
            (32, super::mailbox::PIXEL_ORDER_BGR) => Some(Self::Bgr888),
            (16, _) => Some(Self::Rgb565),
            (8, _) => Some(Self::Indexed8),
            _ => None,
        }
    }

    /// Whether the format is a 32-bit channel-ordered surface (RGB or BGR).
    #[must_use]
    pub const fn is_32bpp_ordered(self) -> bool {
        matches!(self, Self::Rgb888 | Self::Bgr888)
    }

    /// Bytes occupied by one pixel.
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb888 | Self::Bgr888 => 4,
            Self::Rgb565 => 2,
            Self::Indexed8 => 1,
        }
    }

    /// The packed value written for `color`.
    ///
    /// `Rgb888` is emitted little-endian in RGB byte order (byte 0 is red), matching
    /// `PIXEL_ORDER_RGB`; `Bgr888` matches `PIXEL_ORDER_BGR` (byte 0 is blue). White remains
    /// `0x00ff_ffff` and black `0` in both 32-bit orders.
    #[must_use]
    pub const fn encode(self, color: Color) -> u32 {
        match self {
            Self::Rgb888 => {
                (color.red() as u32) | ((color.green() as u32) << 8) | ((color.blue() as u32) << 16)
            }
            Self::Bgr888 => {
                (color.blue() as u32) | ((color.green() as u32) << 8) | ((color.red() as u32) << 16)
            }
            Self::Rgb565 => {
                (((color.red() >> 3) as u32) << 11)
                    | (((color.green() >> 2) as u32) << 5)
                    | ((color.blue() >> 3) as u32)
            }
            Self::Indexed8 => match color {
                Color::Black => 0,
                Color::Red => 1,
                Color::Green => 2,
                Color::Yellow => 3,
                Color::Blue => 4,
                Color::Magenta => 5,
                Color::Cyan => 6,
                Color::White | Color::BrightWhite => 0xff,
                Color::BrightBlack => 8,
                Color::BrightRed => 9,
                Color::BrightGreen => 10,
                Color::BrightYellow => 11,
                Color::BrightBlue => 12,
                Color::BrightMagenta => 13,
                Color::BrightCyan => 14,
                Color::Rgb(red, green, blue) => {
                    let r = red >= 0x80;
                    let g = green >= 0x80;
                    let b = blue >= 0x80;
                    match (r, g, b) {
                        (false, false, false) => 0,
                        (true, false, false) => 1,
                        (false, true, false) => 2,
                        (true, true, false) => 3,
                        (false, false, true) => 4,
                        (true, false, true) => 5,
                        (false, true, true) => 6,
                        (true, true, true) => 0xff,
                    }
                }
            },
        }
    }
}

#[cfg(test)]
#[path = "pixel_ut.rs"]
mod tests;
