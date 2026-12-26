// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Complete UI colour tokens shared by rtop and Raven Setup.

use crate::palette::{Palette, Rgb, Role};

/// Full UI palette derived from a semantic [`Palette`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiPalette {
    /// Main background surface.
    pub surface: Rgb,
    /// Selected row or panel background.
    pub selected: Rgb,
    /// Darker overlay and modal background.
    pub overlay: Rgb,
    /// Primary foreground text.
    pub fg: Rgb,
    /// Text used inside dark modal panels.
    pub modal_fg: Rgb,
    /// High-contrast text and active highlights.
    pub button_fg: Rgb,
    /// Secondary text.
    pub muted: Rgb,
    /// Dividers and borders.
    pub divider: Rgb,
    /// Section headings and secondary emphasis.
    pub highlight: Rgb,
    /// Primary accent.
    pub primary: Rgb,
    /// Popup frame and active-emphasis colour.
    pub popup_border: Rgb,
    /// Processing-title ramp.
    pub processing: [Rgb; 5],
    /// Success ramp.
    pub success: [Rgb; 3],
    /// Warning ramp.
    pub warning: [Rgb; 3],
    /// Error ramp.
    pub error: [Rgb; 3],
    /// Flame/heat ramp.
    pub flame: [Rgb; 6],
    /// Average/line-chart colour.
    pub average: Rgb,
    /// Selected button background.
    pub button_selected_bg: Rgb,
    /// Unselected button background.
    pub button_unselected_bg: Rgb,
    /// Quit modal frame gradient stops.
    pub quit_frame: [Rgb; 5],
    /// Quit modal headline gradient stops.
    pub quit_message: [Rgb; 5],
}

fn lerp(from: Rgb, to: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let channel = |a: u8, b: u8| {
        let value = f32::from(a) + (f32::from(b) - f32::from(a)) * t;
        if value <= 0.0 {
            0
        } else if value >= 255.0 {
            255
        } else {
            (value + 0.5) as u8
        }
    };
    Rgb::new(
        channel(from.r, to.r),
        channel(from.g, to.g),
        channel(from.b, to.b),
    )
}

impl UiPalette {
    /// The exact RavenBSD palette inferred from rtop plus Raven Setup's UI roles.
    #[must_use]
    pub fn ravenbsd() -> Self {
        let rgb = Rgb::new;
        Self {
            surface: rgb(0x26, 0x26, 0x26),      // xterm 235
            selected: rgb(0x3a, 0x3a, 0x3a),     // xterm 237
            overlay: rgb(0x1c, 0x1c, 0x1c),      // xterm 234
            fg: rgb(0xda, 0xda, 0xda),           // xterm 253
            modal_fg: rgb(0xee, 0xee, 0xee),     // xterm 255
            button_fg: rgb(0xff, 0xff, 0xff),    // xterm 231
            muted: rgb(0x80, 0x80, 0x80),        // xterm 244
            divider: rgb(0x4e, 0x4e, 0x4e),      // xterm 239
            highlight: rgb(0xaf, 0x5f, 0xaf),    // xterm 133
            primary: rgb(0xff, 0x00, 0xd7),      // xterm 200
            popup_border: rgb(0xff, 0x5f, 0xaf), // xterm 205
            processing: [
                rgb(0x5f, 0x00, 0xff), // xterm 57
                rgb(0x5f, 0x00, 0xaf), // xterm 55
                rgb(0x87, 0x00, 0xd7), // xterm 92
                rgb(0xaf, 0x00, 0xff), // xterm 129
                rgb(0xd7, 0x00, 0xff), // xterm 165
            ],
            success: [
                rgb(0x00, 0x5f, 0x5f), // xterm 23
                rgb(0x00, 0xd7, 0xaf), // xterm 43
                rgb(0x00, 0xff, 0xaf), // xterm 49
            ],
            warning: [
                rgb(0xaf, 0x5f, 0x00), // xterm 130
                rgb(0xd7, 0x5f, 0x00), // xterm 166
                rgb(0xd7, 0xaf, 0x00), // xterm 178
            ],
            error: [
                rgb(0xaf, 0x00, 0x5f), // xterm 125
                rgb(0xd7, 0x00, 0x5f), // xterm 161
                rgb(0xff, 0x00, 0x87), // xterm 198
            ],
            flame: [
                rgb(0xff, 0x00, 0x87), // xterm 198
                rgb(0xff, 0x5f, 0x87), // xterm 204
                rgb(0xff, 0x87, 0x87), // xterm 210
                rgb(0xff, 0xaf, 0x87), // xterm 216
                rgb(0xff, 0xd7, 0x87), // xterm 222
                rgb(0xff, 0xff, 0x87), // xterm 228
            ],
            average: rgb(0xd7, 0xff, 0xaf),              // xterm 193
            button_selected_bg: rgb(0xff, 0x5f, 0xaf),   // xterm 205
            button_unselected_bg: rgb(0x94, 0x94, 0x94), // xterm 246
            quit_frame: [
                rgb(0xff, 0x5f, 0xaf), // xterm 205
                rgb(0x87, 0x5f, 0xff), // xterm 99
                rgb(0x00, 0xff, 0xff), // xterm 51
                rgb(0x87, 0x5f, 0xff), // xterm 99
                rgb(0xff, 0x5f, 0xaf), // xterm 205
            ],
            quit_message: [
                rgb(0xff, 0xff, 0xaf), // xterm 229
                rgb(0xff, 0xd7, 0x5f), // xterm 221
                rgb(0xff, 0xaf, 0x87), // xterm 216
                rgb(0xff, 0x87, 0x87), // xterm 210
                rgb(0xff, 0x5f, 0x87), // xterm 204
            ],
        }
    }

    /// Explicit monochrome UI tokens with many subtle grey levels.
    #[must_use]
    pub fn mono() -> Self {
        let rgb = Rgb::new;
        Self {
            surface: rgb(0x0d, 0x0d, 0x0d),
            selected: rgb(0x1f, 0x1f, 0x1f),
            overlay: rgb(0x06, 0x06, 0x06),
            fg: rgb(0xde, 0xde, 0xde),
            modal_fg: rgb(0xf2, 0xf2, 0xf2),
            button_fg: rgb(0xff, 0xff, 0xff),
            muted: rgb(0x8a, 0x8a, 0x8a),
            divider: rgb(0x34, 0x34, 0x34),
            highlight: rgb(0xe8, 0xe8, 0xe8),
            primary: rgb(0xf6, 0xf6, 0xf6),
            popup_border: rgb(0xfa, 0xfa, 0xfa),
            processing: [
                rgb(0x30, 0x30, 0x30),
                rgb(0x40, 0x40, 0x40),
                rgb(0x58, 0x58, 0x58),
                rgb(0x7e, 0x7e, 0x7e),
                rgb(0xb4, 0xb4, 0xb4),
            ],
            success: [
                rgb(0x78, 0x78, 0x78),
                rgb(0xa4, 0xa4, 0xa4),
                rgb(0xc8, 0xc8, 0xc8),
            ],
            warning: [
                rgb(0x6c, 0x6c, 0x6c),
                rgb(0x92, 0x92, 0x92),
                rgb(0xb4, 0xb4, 0xb4),
            ],
            error: [
                rgb(0xa0, 0xa0, 0xa0),
                rgb(0xcc, 0xcc, 0xcc),
                rgb(0xf8, 0xf8, 0xf8),
            ],
            flame: [
                rgb(0x98, 0x98, 0x98),
                rgb(0xae, 0xae, 0xae),
                rgb(0xc2, 0xc2, 0xc2),
                rgb(0xd4, 0xd4, 0xd4),
                rgb(0xe4, 0xe4, 0xe4),
                rgb(0xf4, 0xf4, 0xf4),
            ],
            average: rgb(0xc0, 0xc0, 0xc0),
            button_selected_bg: rgb(0x6c, 0x6c, 0x6c),
            button_unselected_bg: rgb(0x40, 0x40, 0x40),
            quit_frame: [
                rgb(0xb0, 0xb0, 0xb0),
                rgb(0x90, 0x90, 0x90),
                rgb(0x70, 0x70, 0x70),
                rgb(0x90, 0x90, 0x90),
                rgb(0xb0, 0xb0, 0xb0),
            ],
            quit_message: [
                rgb(0xe0, 0xe0, 0xe0),
                rgb(0xd8, 0xd8, 0xd8),
                rgb(0xd0, 0xd0, 0xd0),
                rgb(0xc8, 0xc8, 0xc8),
                rgb(0xc0, 0xc0, 0xc0),
            ],
        }
    }

    /// Explicit Dracula UI tokens: red highlight gradations over a greyscale base.
    #[must_use]
    pub fn dracula() -> Self {
        let red = Rgb::new;
        let grey = |level: u8| Rgb::new(level, level, level);
        Self {
            surface: grey(0x0f),
            selected: grey(0x23),
            overlay: grey(0x07),
            fg: grey(0xe0),
            modal_fg: grey(0xf2),
            button_fg: grey(0xff),
            muted: grey(0x8c),
            divider: grey(0x3a),
            highlight: red(0xff, 0x6b, 0x6b),
            primary: red(0xe6, 0x39, 0x46),
            popup_border: red(0xff, 0x4d, 0x5a),
            processing: [
                red(0xff, 0x7b, 0x7b),
                red(0xf0, 0x4b, 0x56),
                red(0xc9, 0x18, 0x2b),
                red(0x8a, 0x0b, 0x1c),
                red(0x4a, 0x00, 0x08),
            ],
            success: [
                Rgb::new(0xb0, 0xdc, 0xb0),
                Rgb::new(0xc4, 0xf2, 0xc4),
                Rgb::new(0xd0, 0xff, 0xd0),
            ],
            warning: [grey(0x6e), grey(0x94), grey(0xb6)],
            error: [
                Rgb::new(0x7a, 0x06, 0x16),
                Rgb::new(0xc9, 0x18, 0x2b),
                Rgb::new(0xff, 0x4d, 0x5a),
            ],
            flame: [
                grey(0x88),
                grey(0xa0),
                grey(0xb8),
                grey(0xcc),
                grey(0xe0),
                grey(0xf2),
            ],
            average: grey(0xc0),
            button_selected_bg: red(0xa4, 0x13, 0x2c),
            button_unselected_bg: grey(0x40),
            quit_frame: [
                red(0xff, 0x6b, 0x6b),
                red(0xc9, 0x18, 0x2b),
                red(0x7a, 0x06, 0x16),
                red(0xc9, 0x18, 0x2b),
                red(0xff, 0x6b, 0x6b),
            ],
            quit_message: [
                red(0xff, 0xb3, 0xb3),
                red(0xff, 0x85, 0x85),
                red(0xff, 0x5a, 0x67),
                red(0xe6, 0x39, 0x46),
                red(0xc1, 0x12, 0x1f),
            ],
        }
    }

    /// Resolve a semantic palette to UI tokens.
    ///
    /// The exact RavenBSD palette keeps its rtop/setup ramps one-to-one; other palettes derive
    /// their ramps from the semantic roles.
    #[must_use]
    pub fn from_palette(palette: &Palette) -> Self {
        if palette == &Palette::ravenbsd() {
            return Self::ravenbsd();
        }
        if palette == &Palette::mono() {
            return Self::mono();
        }
        if palette == &Palette::dracula() {
            return Self::dracula();
        }
        let surface = palette.background;
        let fg = palette.get(Role::Path);
        let primary = palette.get(Role::Accent);
        let highlight = palette.get(Role::Keyword);
        let popup_border = highlight;
        let success = palette.get(Role::Success);
        let warning = palette.get(Role::Warning);
        let error = palette.get(Role::Error);
        let average = palette.get(Role::Info);
        let shade = |colour, t| lerp(surface, colour, t);
        Self {
            surface,
            selected: shade(fg, 0.12),
            overlay: Rgb::new(surface.r / 3, surface.g / 3, surface.b / 3),
            fg,
            modal_fg: fg,
            button_fg: fg,
            muted: palette.get(Role::Muted),
            divider: palette.get(Role::Border),
            highlight,
            primary,
            popup_border,
            processing: [
                shade(highlight, 0.35),
                shade(highlight, 0.40),
                shade(highlight, 0.55),
                shade(highlight, 0.76),
                highlight,
            ],
            success: [shade(success, 0.42), shade(success, 0.72), success],
            warning: [shade(warning, 0.60), shade(warning, 0.83), warning],
            error: [shade(error, 0.65), shade(error, 0.83), error],
            flame: core::array::from_fn(|i| lerp(error, warning, i as f32 / 5.0)),
            average,
            button_selected_bg: popup_border,
            button_unselected_bg: shade(fg, 0.55),
            quit_frame: [popup_border, primary, average, primary, popup_border],
            quit_message: [
                warning,
                lerp(warning, error, 0.25),
                lerp(warning, error, 0.50),
                lerp(warning, error, 0.75),
                error,
            ],
        }
    }
}

#[cfg(test)]
#[path = "ui_ut.rs"]
mod tests;
