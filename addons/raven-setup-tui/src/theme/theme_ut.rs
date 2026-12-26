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
        theme.overlay,
        theme.fg,
        theme.modal_fg,
        theme.button_fg,
        theme.muted,
        theme.divider,
        theme.highlight,
        theme.primary,
        theme.popup_border,
        theme.average,
        theme.button_selected_bg,
        theme.button_unselected_bg,
    ] {
        assert_eq!(color, Color::Reset);
    }
    assert!(theme.processing.iter().all(|&color| color == Color::Reset));
    assert!(theme.success.iter().all(|&color| color == Color::Reset));
    assert!(theme.warning.iter().all(|&color| color == Color::Reset));
    assert!(theme.error.iter().all(|&color| color == Color::Reset));
    assert!(theme.flame.iter().all(|&color| color == Color::Reset));
    assert!(theme.quit_frame.iter().all(|&color| color == Color::Reset));
    assert!(
        theme
            .quit_message
            .iter()
            .all(|&color| color == Color::Reset)
    );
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
fn ravenbsd_resolves_exact_rtop_and_setup_tokens() {
    let theme = DashboardTheme::resolve(None, Some(Palette::ravenbsd()));
    assert_eq!(theme.surface, Color::Rgb(0x26, 0x26, 0x26));
    assert_eq!(theme.selected, Color::Rgb(0x3a, 0x3a, 0x3a));
    assert_eq!(theme.overlay, Color::Rgb(0x1c, 0x1c, 0x1c));
    assert_eq!(theme.fg, Color::Rgb(0xda, 0xda, 0xda));
    assert_eq!(theme.modal_fg, Color::Rgb(0xee, 0xee, 0xee));
    assert_eq!(theme.button_fg, Color::Rgb(0xff, 0xff, 0xff));
    assert_eq!(theme.muted, Color::Rgb(0x80, 0x80, 0x80));
    assert_eq!(theme.divider, Color::Rgb(0x4e, 0x4e, 0x4e));
    assert_eq!(theme.highlight, Color::Rgb(0xaf, 0x5f, 0xaf));
    assert_eq!(theme.primary, Color::Rgb(0xff, 0x00, 0xd7));
    assert_eq!(theme.popup_border, Color::Rgb(0xff, 0x5f, 0xaf));
    assert_eq!(theme.processing[0], Color::Rgb(0x5f, 0x00, 0xff));
    assert_eq!(theme.processing[4], Color::Rgb(0xd7, 0x00, 0xff));
    assert_eq!(theme.success[0], Color::Rgb(0x00, 0x5f, 0x5f));
    assert_eq!(theme.warning[2], Color::Rgb(0xd7, 0xaf, 0x00));
    assert_eq!(theme.error[2], Color::Rgb(0xff, 0x00, 0x87));
    assert_eq!(theme.flame[5], Color::Rgb(0xff, 0xff, 0x87));
    assert_eq!(theme.average, Color::Rgb(0xd7, 0xff, 0xaf));
    assert_eq!(theme.button_selected_bg, Color::Rgb(0xff, 0x5f, 0xaf));
    assert_eq!(theme.button_unselected_bg, Color::Rgb(0x94, 0x94, 0x94));
    assert_eq!(theme.quit_frame[1], Color::Rgb(0x87, 0x5f, 0xff));
    assert_eq!(theme.quit_frame[2], Color::Rgb(0x00, 0xff, 0xff));
    assert_eq!(theme.quit_message[0], Color::Rgb(0xff, 0xff, 0xaf));
    assert_eq!(theme.overlay_surface(), Color::Rgb(0x1c, 0x1c, 0x1c));
}

#[test]
fn dracula_keeps_success_greenish_white_and_error_red() {
    let theme = DashboardTheme::from_palette(&Palette::dracula());
    assert_eq!(
        theme.semantic_color("success"),
        Color::Rgb(0xd0, 0xff, 0xd0)
    );
    assert_eq!(theme.semantic_color("error"), Color::Rgb(0xff, 0x4d, 0x5a));
}

#[test]
fn missing_configuration_uses_ravenbsd_indexed_defaults() {
    let theme = DashboardTheme::resolve(None, None);
    assert_eq!(theme.surface, Color::Indexed(235));
    assert_eq!(theme.overlay, Color::Indexed(234));
    assert_eq!(theme.popup_border, Color::Indexed(205));
    assert_eq!(theme.highlight, Color::Indexed(133));
    assert_eq!(theme.quit_frame[2], Color::Indexed(51));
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
