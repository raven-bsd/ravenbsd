// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeSet;

use super::*;

#[test]
fn ravenbsd_is_the_default() {
    assert_eq!(Palette::default().name, "ravenbsd");
}

#[test]
fn ravenbsd_matches_the_inferred_rtop_palette() {
    let palette = Palette::ravenbsd();
    assert_eq!(palette.background, Rgb::new(0x26, 0x26, 0x26));
    let expected = [
        (Role::Accent, Rgb::new(0xff, 0x00, 0xd7)),
        (Role::Muted, Rgb::new(0x80, 0x80, 0x80)),
        (Role::Border, Rgb::new(0x4e, 0x4e, 0x4e)),
        (Role::Success, Rgb::new(0x00, 0xff, 0xaf)),
        (Role::Warning, Rgb::new(0xd7, 0xaf, 0x00)),
        (Role::Error, Rgb::new(0xff, 0x00, 0x87)),
        (Role::Info, Rgb::new(0xd7, 0xff, 0xaf)),
        (Role::Path, Rgb::new(0xda, 0xda, 0xda)),
        (Role::Number, Rgb::new(0xd7, 0xaf, 0x00)),
        (Role::String, Rgb::new(0x00, 0xff, 0xaf)),
        (Role::Keyword, Rgb::new(0xaf, 0x5f, 0xaf)),
    ];
    for (role, colour) in expected {
        assert_eq!(palette.get(role), colour, "{role:?}");
    }
}

#[test]
fn every_role_has_a_colour() {
    let palette = Palette::raven_violet();
    for role in Role::ALL {
        assert_ne!(palette.get(role), Rgb::default());
    }
}

#[test]
fn raven_violet_matches_the_architecture_table() {
    let palette = Palette::raven_violet();
    let expected = [
        (Role::Accent, Rgb::new(0xb3, 0x88, 0xff)),
        (Role::Muted, Rgb::new(0x62, 0x72, 0xa4)),
        (Role::Border, Rgb::new(0x44, 0x47, 0x5a)),
        (Role::Success, Rgb::new(0x50, 0xfa, 0x7b)),
        (Role::Warning, Rgb::new(0xff, 0xb8, 0x6c)),
        (Role::Error, Rgb::new(0xff, 0x55, 0x55)),
        (Role::Info, Rgb::new(0x8b, 0xe9, 0xfd)),
        (Role::Path, Rgb::new(0xf8, 0xf8, 0xf2)),
        (Role::Number, Rgb::new(0xff, 0xb8, 0x6c)),
        (Role::String, Rgb::new(0x50, 0xfa, 0x7b)),
        (Role::Keyword, Rgb::new(0xff, 0x79, 0xc6)),
    ];
    for (role, colour) in expected {
        assert_eq!(palette.get(role), colour, "{role:?}");
    }
}

#[test]
fn the_env_spec_is_the_role_order() {
    let palette = Palette::raven_violet();
    assert_eq!(
        palette.to_env_spec(),
        "#b388ff:#6272a4:#44475a:#50fa7b:#ffb86c:#ff5555:#8be9fd:#f8f8f2:#ffb86c:#50fa7b:#ff79c6"
    );
}

#[test]
fn the_env_spec_round_trips() {
    let palette = Palette::default();
    assert_eq!(
        Palette::from_env_spec(&palette.to_env_spec()),
        Some(palette)
    );
    assert_eq!(
        Palette::from_env_spec(
            "ff00d7:808080:4e4e4e:00ffaf:d7af00:ff0087:d7ffaf:dadada:d7af00:00ffaf:af5faf"
        ),
        Some(Palette::ravenbsd())
    );
}

#[test]
fn the_env_spec_rejects_bad_shapes() {
    let palette = Palette::raven_violet();
    let mut short = palette.to_env_spec();
    short.truncate(short.rfind(':').unwrap_or(0));
    assert_eq!(Palette::from_env_spec(&short), None);
    assert_eq!(Palette::from_env_spec(""), None);
    assert_eq!(
        Palette::from_env_spec(&format!("{}:", palette.to_env_spec())),
        None
    );
    let mut invalid = palette.to_env_spec();
    let index = invalid.find('#').unwrap_or(0);
    invalid.replace_range(index + 1..index + 2, "x");
    assert_eq!(Palette::from_env_spec(&invalid), None);
}

#[test]
fn hex_round_trips() {
    let colour = Rgb::new(0xb3, 0x88, 0xff);
    assert_eq!(Rgb::parse_hex(&colour.to_hex()), Some(colour));
}

#[test]
fn invalid_hex_is_refused() {
    assert!(Rgb::parse_hex("violet").is_none());
    assert!(Rgb::parse_hex("#12345").is_none());
}

#[test]
fn classic_and_mono_are_builtins() {
    assert_eq!(Palette::builtin("ravenbsd"), Some(Palette::ravenbsd()));
    assert_eq!(
        Palette::builtin("raven-violet"),
        Some(Palette::raven_violet())
    );
    assert!(Palette::builtin("classic").is_some());
    assert!(Palette::builtin("mono").is_some());
    assert!(Palette::builtin("nope").is_none());
}

#[test]
fn typical_themes_are_builtins_and_listed() {
    let names = Palette::builtin_names();
    for name in [
        "ravenbsd",
        "mono",
        "classic",
        "raven-violet",
        "dracula",
        "nord",
        "gruvbox-dark",
        "solarized-dark",
        "one-dark",
        "tokyo-night",
    ] {
        assert!(names.contains(&name), "missing builtin name `{name}`");
        let palette = Palette::builtin(name).unwrap_or_else(|| panic!("builtin `{name}`"));
        assert_eq!(palette.name, name);
        for role in Role::ALL {
            assert_ne!(palette.get(role), palette.background, "{name}:{role:?}");
        }
    }
}

#[test]
fn dracula_uses_red_highlights_and_greys_elsewhere() {
    let palette = Palette::dracula();
    assert_eq!(palette.name, "dracula");
    assert_eq!(palette.background.r, palette.background.g);
    assert_eq!(palette.background.g, palette.background.b);
    for role in [Role::Accent, Role::Keyword, Role::Error] {
        let color = palette.get(role);
        assert!(color.r > color.g && color.r > color.b, "{role:?}");
    }
    let success = palette.get(Role::Success);
    assert!(success.g > success.r, "success is slightly greenish");
    assert_eq!(success.r, success.b);
    assert!(success.r > 0xc0, "success stays bright white");
    for role in [
        Role::Muted,
        Role::Border,
        Role::Warning,
        Role::Info,
        Role::Path,
        Role::Number,
        Role::String,
    ] {
        let color = palette.get(role);
        assert_eq!(color.r, color.g, "{role:?}");
        assert_eq!(color.g, color.b, "{role:?}");
    }
}

#[test]
fn mono_uses_distinct_subtle_grey_levels() {
    let palette = Palette::mono();
    let mut levels = BTreeSet::new();
    assert_eq!(palette.background.r, palette.background.g);
    assert_eq!(palette.background.g, palette.background.b);
    for role in Role::ALL {
        let color = palette.get(role);
        assert_eq!(color.r, color.g, "{role:?}");
        assert_eq!(color.g, color.b, "{role:?}");
        levels.insert(color.r);
    }
    assert_eq!(levels.len(), Role::ALL.len());
    assert!(levels.contains(&0x33));
    assert!(levels.contains(&0xf0));
}
