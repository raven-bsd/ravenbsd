// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::io::IsTerminal;
use std::path::Path;

use ratatui::style::Color;
use ratatui_glamour::color::{indexed_to_rgb, lerp_color};
use raven_theme::{Palette, ThemeFile, UiPalette};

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
    pub overlay: Color,
    pub fg: Color,
    pub modal_fg: Color,
    pub button_fg: Color,
    pub muted: Color,
    pub divider: Color,
    pub highlight: Color,
    pub primary: Color,
    pub popup_border: Color,
    pub processing: [Color; 5],
    pub success: [Color; 3],
    pub warning: [Color; 3],
    pub error: [Color; 3],
    pub flame: [Color; 6],
    pub average: Color,
    pub button_selected_bg: Color,
    pub button_unselected_bg: Color,
    pub quit_frame: [Color; 5],
    pub quit_message: [Color; 5],
}

impl Default for DashboardTheme {
    fn default() -> Self {
        let ix = Color::Indexed;
        Self {
            surface: ix(235),
            selected: ix(237),
            overlay: ix(234),
            fg: ix(253),
            modal_fg: ix(255),
            button_fg: ix(231),
            muted: ix(244),
            divider: ix(239),
            highlight: ix(133),
            primary: ix(200),
            popup_border: ix(205),
            processing: [57, 55, 92, 129, 165].map(ix),
            success: [23, 43, 49].map(ix),
            warning: [130, 166, 178].map(ix),
            error: [125, 161, 198].map(ix),
            flame: [198, 204, 210, 216, 222, 228].map(ix),
            average: ix(193),
            button_selected_bg: ix(205),
            button_unselected_bg: ix(246),
            quit_frame: [205, 99, 51, 99, 205].map(ix),
            quit_message: [229, 221, 216, 210, 204].map(ix),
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

    /// Convert a semantic palette into the complete dashboard UI theme.
    pub fn from_palette(palette: &Palette) -> Self {
        Self::from_ui(UiPalette::from_palette(palette))
    }

    fn from_ui(ui: UiPalette) -> Self {
        let rgb = |raven_theme::Rgb { r, g, b }| Color::Rgb(r, g, b);
        Self {
            surface: rgb(ui.surface),
            selected: rgb(ui.selected),
            overlay: rgb(ui.overlay),
            fg: rgb(ui.fg),
            modal_fg: rgb(ui.modal_fg),
            button_fg: rgb(ui.button_fg),
            muted: rgb(ui.muted),
            divider: rgb(ui.divider),
            highlight: rgb(ui.highlight),
            primary: rgb(ui.primary),
            popup_border: rgb(ui.popup_border),
            processing: ui.processing.map(rgb),
            success: ui.success.map(rgb),
            warning: ui.warning.map(rgb),
            error: ui.error.map(rgb),
            flame: ui.flame.map(rgb),
            average: rgb(ui.average),
            button_selected_bg: rgb(ui.button_selected_bg),
            button_unselected_bg: rgb(ui.button_unselected_bg),
            quit_frame: ui.quit_frame.map(rgb),
            quit_message: ui.quit_message.map(rgb),
        }
    }

    /// No-colour terminal fallback.
    pub fn plain() -> Self {
        Self {
            surface: Color::Reset,
            selected: Color::Reset,
            overlay: Color::Reset,
            fg: Color::Reset,
            modal_fg: Color::Reset,
            button_fg: Color::Reset,
            muted: Color::Reset,
            divider: Color::Reset,
            highlight: Color::Reset,
            primary: Color::Reset,
            popup_border: Color::Reset,
            processing: [Color::Reset; 5],
            success: [Color::Reset; 3],
            warning: [Color::Reset; 3],
            error: [Color::Reset; 3],
            flame: [Color::Reset; 6],
            average: Color::Reset,
            button_selected_bg: Color::Reset,
            button_unselected_bg: Color::Reset,
            quit_frame: [Color::Reset; 5],
            quit_message: [Color::Reset; 5],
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
        self.overlay
    }

    /// Load the palette for the current terminal.
    pub fn load(mode: ColorMode) -> Self {
        let term = std::env::var("TERM").unwrap_or_default();
        let enabled = Self::enabled(
            mode,
            std::io::stdout().is_terminal(),
            std::env::var_os("NO_COLOR").is_some(),
            term == "dumb",
        );
        Self::load_with_system(enabled, &ThemeFile::system_path())
    }

    /// Load the configured palette using `system` as the system theme path.
    pub fn load_with_system(colour_enabled: bool, system: &Path) -> Self {
        if !colour_enabled {
            return Self::plain();
        }
        let env = Palette::from_env();
        let configured = Self::configured(&ThemeFile::user_path(), system);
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
