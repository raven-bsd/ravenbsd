// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::io::IsTerminal;
use std::path::Path;

use ratatui::style::Color;
use ratatui_glamour::color::{indexed_to_rgb, lerp_color};
use raven_theme::{Palette, Role, ThemeFile};

/// Terminal colour preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorMode {
    /// Enable colour only on a capable interactive terminal.
    #[default]
    Auto,
    /// Always emit semantic colours.
    Always,
    /// Never emit semantic colours.
    Never,
}

impl ColorMode {
    /// Parse a `--color` value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "always" | "on" => Some(Self::Always),
            "never" | "off" => Some(Self::Never),
            _ => None,
        }
    }
}

/// Colour roles shared with the rtop System top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DashboardTheme {
    pub surface: Color,
    pub selected: Color,
    pub fg: Color,
    pub muted: Color,
    pub divider: Color,
    pub highlight: Color,
    pub primary: Color,
    pub processing: [Color; 5],
    pub success: [Color; 3],
    pub warning: [Color; 3],
    pub error: [Color; 3],
    pub flame: [Color; 6],
    pub average: Color,
}

impl Default for DashboardTheme {
    fn default() -> Self {
        let ix = Color::Indexed;
        Self {
            surface: ix(235),
            selected: ix(237),
            fg: ix(253),
            muted: ix(244),
            divider: ix(239),
            highlight: ix(133),
            primary: ix(200),
            processing: [57, 55, 92, 129, 165].map(ix),
            success: [23, 43, 49].map(ix),
            warning: [130, 166, 178].map(ix),
            error: [125, 161, 198].map(ix),
            flame: [198, 204, 210, 216, 222, 228].map(ix),
            average: ix(193),
        }
    }
}

impl DashboardTheme {
    /// Resolve the theme exactly in rtop order: `RAVEN_PALETTE`, configured theme, default.
    pub fn resolve(env: Option<Palette>, configured: Option<Palette>) -> Self {
        match (env, configured) {
            (Some(mut env), configured) => {
                // RAVEN_PALETTE contains roles only; the file can set the surface colour.
                if let Some(configured) = configured {
                    env.background = configured.background;
                }
                Self::from_palette(&env)
            }
            (None, Some(configured)) => Self::from_palette(&configured),
            (None, None) => Self::default(),
        }
    }

    /// Locate the first valid configured theme file.
    pub fn configured(user: &Path, system: &Path) -> Option<Palette> {
        [user, system]
            .into_iter()
            .find_map(|path| ThemeFile::from_path(path).ok())
    }

    fn from_palette(palette: &Palette) -> Self {
        let rgb = |raven_theme::Rgb { r, g, b }| Color::Rgb(r, g, b);
        let role = |role| rgb(palette.get(role));
        let surface = rgb(palette.background);
        let fg = role(Role::Path);
        let primary = role(Role::Accent);
        let highlight = role(Role::Keyword);
        let success = role(Role::Success);
        let warning = role(Role::Warning);
        let error = role(Role::Error);
        let shade = |color, t| lerp_color(surface, color, t);
        Self {
            surface,
            selected: shade(fg, 0.12),
            fg,
            muted: role(Role::Muted),
            divider: role(Role::Border),
            highlight,
            primary,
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
            flame: std::array::from_fn(|i| lerp_color(error, warning, i as f32 / 5.0)),
            average: role(Role::Info),
        }
    }

    /// No-colour terminal fallback.
    pub fn plain() -> Self {
        Self {
            surface: Color::Reset,
            selected: Color::Reset,
            fg: Color::Reset,
            muted: Color::Reset,
            divider: Color::Reset,
            highlight: Color::Reset,
            primary: Color::Reset,
            processing: [Color::Reset; 5],
            success: [Color::Reset; 3],
            warning: [Color::Reset; 3],
            error: [Color::Reset; 3],
            flame: [Color::Reset; 6],
            average: Color::Reset,
        }
    }

    /// Whether this mode enables colour.
    pub fn enabled(mode: ColorMode, is_terminal: bool, no_color: bool, term_dumb: bool) -> bool {
        match mode {
            ColorMode::Always => true,
            ColorMode::Never => false,
            ColorMode::Auto => is_terminal && !no_color && !term_dumb,
        }
    }

    /// Map a semantic tone name to its bright theme colour.
    pub fn semantic_color(&self, tone: &str) -> Color {
        match tone {
            "success" => self.success[2],
            "warning" => self.warning[2],
            "error" => self.error[2],
            "muted" => self.muted,
            "accent" => self.primary,
            "info" => self.average,
            "normal" | "fg" | "default" => self.fg,
            _ => self.fg,
        }
    }

    /// Darker surface used by document-style overlay panels.
    pub fn overlay_surface(&self) -> Color {
        if self.surface == Color::Reset || self.fg == Color::Reset {
            return Color::Reset;
        }
        if let Color::Rgb(r, g, b) = self.surface {
            return Color::Rgb(r / 3, g / 3, b / 3);
        }
        let target = match self.surface {
            Color::Indexed(_) => Color::Indexed(16),
            other => other,
        };
        lerp_color(self.surface, target, 0.72)
    }

    /// Load the palette for the current terminal.
    pub fn load(mode: ColorMode) -> Self {
        let term = std::env::var("TERM").unwrap_or_default();
        if !Self::enabled(
            mode,
            std::io::stdout().is_terminal(),
            std::env::var_os("NO_COLOR").is_some(),
            term == "dumb",
        ) {
            return Self::plain();
        }
        let env = Palette::from_env();
        let configured = Self::configured(&ThemeFile::user_path(), &ThemeFile::system_path());
        Self::resolve(env, configured)
    }
}

/// Pick a Unicode glyph or its ASCII fallback.
pub fn glyph(unicode: &'static str, ascii: &'static str, ascii_mode: bool) -> &'static str {
    if ascii_mode { ascii } else { unicode }
}

/// Interpolate a title rule colour, quantizing indexed endpoints like rtop.
pub fn title_gradient(from: Color, to: Color, t: f32) -> Color {
    if t == 0.0 {
        return from;
    }
    if t == 1.0 {
        return to;
    }
    let mixed = lerp_color(from, to, t);
    let (Color::Indexed(_), Color::Indexed(_), Color::Rgb(r, g, b)) = (from, to, mixed) else {
        return mixed;
    };
    let target = (i32::from(r), i32::from(g), i32::from(b));
    let best = (16u8..=255)
        .min_by_key(|&index| {
            let (r, g, b) = indexed_to_rgb(index);
            (i32::from(r) - target.0).pow(2)
                + (i32::from(g) - target.1).pow(2)
                + (i32::from(b) - target.2).pow(2)
        })
        .unwrap_or(16);
    Color::Indexed(best)
}

#[cfg(test)]
#[path = "theme_ut.rs"]
mod tests;
