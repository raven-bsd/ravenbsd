// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use ratatui::style::Color;
use raven_theme::{Palette, Rgb};

use super::{ColorMode, DashboardTheme, glyph, title_gradient};

#[test]
fn color_decision_respects_mode_tty_no_color_and_dumb_term() {
    assert!(!DashboardTheme::enabled(
        ColorMode::Auto,
        false,
        false,
        false
    ));
    assert!(DashboardTheme::enabled(ColorMode::Auto, true, false, false));
    assert!(!DashboardTheme::enabled(ColorMode::Auto, true, true, false));
    assert!(!DashboardTheme::enabled(ColorMode::Auto, true, false, true));
    assert!(DashboardTheme::enabled(
        ColorMode::Always,
        false,
        true,
        true
    ));
    assert!(!DashboardTheme::enabled(
        ColorMode::Never,
        true,
        false,
        false
    ));
}

#[test]
fn plain_theme_has_reset_colors_and_ascii_glyph_fallback() {
    let theme = DashboardTheme::plain();
    for color in [
        theme.surface,
        theme.selected,
        theme.fg,
        theme.muted,
        theme.divider,
        theme.highlight,
        theme.primary,
        theme.average,
    ] {
        assert_eq!(color, Color::Reset);
    }
    assert!(theme.processing.iter().all(|&color| color == Color::Reset));
    assert!(theme.success.iter().all(|&color| color == Color::Reset));
    assert!(theme.warning.iter().all(|&color| color == Color::Reset));
    assert!(theme.error.iter().all(|&color| color == Color::Reset));
    assert!(theme.flame.iter().all(|&color| color == Color::Reset));
    assert_eq!(glyph("\u{e0b2}", "<", false), "\u{e0b2}");
    assert_eq!(glyph("\u{e0b2}", "<", true), "<");
}

#[test]
fn resolve_prefers_env_roles_and_keeps_configured_background() {
    let mut env = Palette::raven_violet();
    env.set(raven_theme::Role::Accent, Rgb::new(0x11, 0x22, 0x33));
    let mut configured = Palette::mono();
    configured.background = Rgb::new(0x01, 0x02, 0x03);
    let theme = DashboardTheme::resolve(Some(env), Some(configured));
    assert_eq!(theme.surface, Color::Rgb(0x01, 0x02, 0x03));
    assert_eq!(theme.primary, Color::Rgb(0x11, 0x22, 0x33));

    let configured_only = DashboardTheme::resolve(None, Some(Palette::classic()));
    assert_eq!(
        configured_only.primary,
        Color::Rgb(
            Palette::classic().get(raven_theme::Role::Accent).r,
            Palette::classic().get(raven_theme::Role::Accent).g,
            Palette::classic().get(raven_theme::Role::Accent).b,
        )
    );
}

#[test]
fn title_gradient_quantizes_indexed_endpoints_and_preserves_rgb() {
    let mixed = title_gradient(Color::Indexed(133), Color::Indexed(200), 0.5);
    assert!(
        matches!(mixed, Color::Indexed(_)),
        "indexed endpoints quantize"
    );
    assert_eq!(
        title_gradient(Color::Rgb(10, 20, 30), Color::Rgb(20, 40, 60), 0.0),
        Color::Rgb(10, 20, 30)
    );
    assert_eq!(
        title_gradient(Color::Rgb(10, 20, 30), Color::Rgb(20, 40, 60), 1.0),
        Color::Rgb(20, 40, 60)
    );
}
