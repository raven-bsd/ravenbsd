// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use ratatui::style::Color;
use ratatui_glamour::color::lerp_color;
use raven_theme::{Decision, Palette, Role, ThemeFile};
use std::{io::IsTerminal, path::Path};

/// Colour roles used by SysInspect's System top. The fallback keys retain the
/// donor's xterm palette indices, including its cold neutrals and pink ramps.
#[derive(Clone, Copy)]
pub(crate) struct DashboardTheme {
    pub(crate) background: Color,
    pub(crate) surface: Color,
    pub(crate) shadow: Color,
    pub(crate) selected: Color,
    pub(crate) fg: Color,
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
}

impl Default for DashboardTheme {
    fn default() -> Self {
        let ix = Color::Indexed;
        Self {
            background: ix(233),
            surface: ix(235),
            shadow: Color::Black,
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
        // ThemeFile::load() supplies Raven Violet even with no configured file.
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
            background: shade(Color::Rgb(0, 0, 0), 0.10),
            surface,
            shadow: shade(fg, 0.02),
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

    fn plain() -> Self {
        Self {
            background: Color::Reset,
            surface: Color::Reset,
            shadow: Color::Reset,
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
}

pub(crate) fn gradient(from: Color, to: Color, amount: f32) -> Color {
    if from == to {
        from
    } else {
        lerp_color(from, to, amount)
    }
}
