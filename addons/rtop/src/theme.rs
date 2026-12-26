// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use ratatui::style::Color;
use ratatui_glamour::color::lerp_color;
use raven_theme::{Decision, Palette, ThemeFile, UiPalette};
use std::{
    io::IsTerminal,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Colour roles used by the rtop dashboard and shared with Raven Setup.
#[derive(Clone, Copy)]
pub(crate) struct DashboardTheme {
    pub(crate) surface: Color,
    pub(crate) selected: Color,
    pub(crate) overlay: Color,
    pub(crate) fg: Color,
    pub(crate) modal_fg: Color,
    pub(crate) button_fg: Color,
    pub(crate) muted: Color,
    pub(crate) divider: Color,
    pub(crate) highlight: Color,
    pub(crate) primary: Color,
    pub(crate) processing: [Color; 5],
    pub(crate) success: [Color; 3],
    pub(crate) warning: [Color; 3],
    pub(crate) error: [Color; 3],
    pub(crate) flame: [Color; 6],
    pub(crate) average: Color,
    pub(crate) button_selected_bg: Color,
    pub(crate) button_unselected_bg: Color,
    pub(crate) quit_frame: [Color; 5],
    pub(crate) quit_message: [Color; 5],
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
    pub(crate) fn load() -> Self {
        let term = std::env::var("TERM").unwrap_or_default();
        if !Decision::Auto.enabled(
            std::io::stdout().is_terminal(),
            std::env::var_os("NO_COLOR").is_some(),
            term == "dumb",
            false,
        ) {
            return Self::plain();
        }
        let env = Palette::from_env();
        let configured = Self::configured(&ThemeFile::user_path(), &ThemeFile::system_path());
        Self::resolve(env, configured)
    }

    pub(crate) fn configured(user: &Path, system: &Path) -> Option<Palette> {
        // ThemeFile::load() supplies RavenBSD even with no configured file.
        [user, system]
            .into_iter()
            .find_map(|path| ThemeFile::from_path(path).ok())
    }

    pub(crate) fn resolve(env: Option<Palette>, configured: Option<Palette>) -> Self {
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

    fn from_palette(palette: &Palette) -> Self {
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

    fn plain() -> Self {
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
}

pub(crate) fn source_stamp() -> Vec<(PathBuf, Option<SystemTime>, Option<u64>)> {
    [ThemeFile::user_path(), ThemeFile::system_path()]
        .into_iter()
        .map(|path| {
            let metadata = std::fs::metadata(&path).ok();
            let modified = metadata.as_ref().and_then(|value| value.modified().ok());
            let length = metadata.as_ref().map(|value| value.len());
            (path, modified, length)
        })
        .collect()
}

pub(crate) fn gradient(from: Color, to: Color, amount: f32) -> Color {
    if from == to {
        from
    } else {
        lerp_color(from, to, amount)
    }
}
