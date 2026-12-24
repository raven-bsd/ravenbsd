// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use ratatui::style::Color;
use ratatui_glamour::color::color_to_rgb;

use super::{ramp_colors, select_crumbs};
use crate::theme::DashboardTheme;

fn luminance(color: Color) -> f32 {
    let (r, g, b) = color_to_rgb(color);
    0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)
}

#[test]
fn title_ramp_goes_dark_to_light_and_ends_at_raven_setup_color() {
    let theme = DashboardTheme::default();
    for count in 2..=6 {
        let colors = ramp_colors(theme, count);
        assert_eq!(colors.len(), count);
        assert_eq!(
            *colors.last().expect("last"),
            theme.processing[2],
            "rightmost crumb keeps the lightest Raven Setup colour"
        );
        for pair in colors.windows(2) {
            assert_ne!(pair[0], pair[1]);
            assert!(
                luminance(pair[0]) < luminance(pair[1]),
                "ramp must get lighter: {pair:?}"
            );
        }
    }
    let three = ramp_colors(theme, 3);
    assert_eq!(three[0], ramp_colors(theme, 3)[0]);
    assert_eq!(three[2], theme.processing[2]);
}

#[test]
fn narrow_title_keeps_last_crumbs_with_ellipsis() {
    let crumbs: Vec<String> = ["System", "Advanced", "A very long active section"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let available = 48;
    let selected = select_crumbs(&crumbs, available, "Raven Setup", None);
    assert!(selected.first().is_some_and(|crumb| crumb == "…"));
    assert_eq!(
        selected.last().map(String::as_str),
        Some("A very long active section")
    );
    assert!(
        super::title_layout_width("Raven Setup", &selected, None) <= available,
        "{selected:?}"
    );
}
