// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::UiPalette;
use crate::palette::{Palette, Rgb};

#[test]
fn ravenbsd_ui_tokens_are_one_to_one_with_the_rtop_palette() {
    let ui = UiPalette::ravenbsd();
    assert_eq!(ui.surface, Rgb::new(0x26, 0x26, 0x26));
    assert_eq!(ui.selected, Rgb::new(0x3a, 0x3a, 0x3a));
    assert_eq!(ui.overlay, Rgb::new(0x1c, 0x1c, 0x1c));
    assert_eq!(ui.fg, Rgb::new(0xda, 0xda, 0xda));
    assert_eq!(ui.muted, Rgb::new(0x80, 0x80, 0x80));
    assert_eq!(ui.divider, Rgb::new(0x4e, 0x4e, 0x4e));
    assert_eq!(ui.highlight, Rgb::new(0xaf, 0x5f, 0xaf));
    assert_eq!(ui.primary, Rgb::new(0xff, 0x00, 0xd7));
    assert_eq!(ui.popup_border, Rgb::new(0xff, 0x5f, 0xaf));
    assert_eq!(ui.average, Rgb::new(0xd7, 0xff, 0xaf));
    assert_eq!(ui.processing[0], Rgb::new(0x5f, 0x00, 0xff));
    assert_eq!(ui.processing[4], Rgb::new(0xd7, 0x00, 0xff));
    assert_eq!(
        ui.success,
        [
            Rgb::new(0x00, 0x5f, 0x5f),
            Rgb::new(0x00, 0xd7, 0xaf),
            Rgb::new(0x00, 0xff, 0xaf),
        ]
    );
    assert_eq!(ui.warning[2], Rgb::new(0xd7, 0xaf, 0x00));
    assert_eq!(ui.error[2], Rgb::new(0xff, 0x00, 0x87));
    assert_eq!(ui.flame[0], Rgb::new(0xff, 0x00, 0x87));
    assert_eq!(ui.flame[5], Rgb::new(0xff, 0xff, 0x87));
    assert_eq!(
        ui.quit_frame,
        [
            Rgb::new(0xff, 0x5f, 0xaf),
            Rgb::new(0x87, 0x5f, 0xff),
            Rgb::new(0x00, 0xff, 0xff),
            Rgb::new(0x87, 0x5f, 0xff),
            Rgb::new(0xff, 0x5f, 0xaf),
        ]
    );
    assert_eq!(
        ui.quit_message,
        [
            Rgb::new(0xff, 0xff, 0xaf),
            Rgb::new(0xff, 0xd7, 0x5f),
            Rgb::new(0xff, 0xaf, 0x87),
            Rgb::new(0xff, 0x87, 0x87),
            Rgb::new(0xff, 0x5f, 0x87),
        ]
    );
    assert_eq!(ui.modal_fg, Rgb::new(0xee, 0xee, 0xee));
    assert_eq!(ui.button_fg, Rgb::new(0xff, 0xff, 0xff));
}

#[test]
fn ravenbsd_palette_resolves_to_exact_ui_tokens() {
    let ui = UiPalette::from_palette(&Palette::ravenbsd());
    assert_eq!(ui, UiPalette::ravenbsd());
    let custom = UiPalette::from_palette(&Palette::raven_violet());
    assert_eq!(custom.surface, Palette::raven_violet().background);
    assert_eq!(
        custom.primary,
        Palette::raven_violet().get(crate::Role::Accent)
    );
    assert_ne!(custom.quit_frame, UiPalette::ravenbsd().quit_frame);
}

#[test]
fn dracula_ui_has_red_highlight_gradations_and_full_greys() {
    let ui = UiPalette::from_palette(&Palette::dracula());
    assert_eq!(ui, UiPalette::dracula());
    let luminance = |color: Rgb| {
        0.2126 * f32::from(color.r) + 0.7152 * f32::from(color.g) + 0.0722 * f32::from(color.b)
    };
    for color in [
        ui.highlight,
        ui.primary,
        ui.popup_border,
        ui.button_selected_bg,
    ] {
        assert!(color.r > color.g && color.r > color.b, "{color:?}");
    }
    for ramp in [
        &ui.processing[..],
        &ui.error[..],
        &ui.quit_frame[..],
        &ui.quit_message[..],
    ] {
        for color in ramp {
            assert!(color.r > color.g && color.r > color.b, "{color:?}");
        }
    }
    for color in ui.success {
        assert!(
            color.g > color.r && color.r == color.b && color.r >= 0xb0,
            "success is bright white with a slight green tint: {color:?}"
        );
    }
    for pair in [
        (ui.processing[0], ui.processing[4]),
        (ui.quit_message[0], ui.quit_message[4]),
    ] {
        assert!(
            luminance(pair.0) > luminance(pair.1),
            "red ramp runs from light to dark blood"
        );
    }

    let mut levels = std::collections::BTreeSet::new();
    let mut check = |colour: Rgb| {
        assert_eq!(colour.r, colour.g);
        assert_eq!(colour.g, colour.b);
        levels.insert(colour.r);
    };
    for colour in [
        ui.surface,
        ui.selected,
        ui.overlay,
        ui.fg,
        ui.modal_fg,
        ui.button_fg,
        ui.muted,
        ui.divider,
        ui.average,
        ui.button_unselected_bg,
    ] {
        check(colour);
    }
    for colour in ui.warning.into_iter().chain(ui.flame) {
        check(colour);
    }
    assert!(levels.len() >= 16, "only {} grey levels", levels.len());
    assert!(levels.first().copied().unwrap_or(255) <= 16);
    assert!(levels.last().copied().unwrap_or(0) >= 240);
}

#[test]
fn mono_ui_tokens_use_many_distinct_greys() {
    let ui = UiPalette::from_palette(&Palette::mono());
    assert_eq!(ui, UiPalette::mono());
    let mut levels = std::collections::BTreeSet::new();
    let mut check = |colour: Rgb| {
        assert_eq!(colour.r, colour.g);
        assert_eq!(colour.g, colour.b);
        levels.insert(colour.r);
    };
    for colour in [
        ui.surface,
        ui.selected,
        ui.overlay,
        ui.fg,
        ui.modal_fg,
        ui.button_fg,
        ui.muted,
        ui.divider,
        ui.highlight,
        ui.primary,
        ui.popup_border,
        ui.average,
        ui.button_selected_bg,
        ui.button_unselected_bg,
    ] {
        check(colour);
    }
    for colour in ui
        .processing
        .into_iter()
        .chain(ui.success)
        .chain(ui.warning)
        .chain(ui.error)
        .chain(ui.flame)
        .chain(ui.quit_frame)
        .chain(ui.quit_message)
    {
        check(colour);
    }
    assert!(levels.len() >= 20, "only {} grey levels", levels.len());
    assert!(levels.first().copied().unwrap_or(255) < 20);
    assert!(levels.last().copied().unwrap_or(0) > 240);
}
