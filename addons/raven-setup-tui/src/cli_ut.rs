// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::PathBuf;

use crate::theme::ColorMode;

use super::parse;

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn defaults_are_host_safe_except_documented_system_paths() {
    let options = parse(Vec::<String>::new()).expect("defaults");
    assert!(!options.demo);
    assert_eq!(options.color, ColorMode::Auto);
    assert!(!options.ascii);
    assert_eq!(
        options.journal_dir,
        PathBuf::from("/var/db/raven/setup/journal")
    );
    assert_eq!(options.theme_path, PathBuf::from("/etc/raven/theme.toml"));
    assert!(options.snapshot.is_none());
    assert!(options.page.is_none());
}

#[test]
fn parses_demo_snapshot_page_and_overrides() {
    let options = parse(args(&[
        "--demo",
        "--color",
        "always",
        "--journal-dir",
        "/tmp/j",
        "--theme=/tmp/theme.toml",
        "--modules-dir",
        "/tmp/mods",
        "--page",
        "appearance/themes",
        "--snapshot",
        "120x40",
        "--ascii",
    ]))
    .expect("options");
    assert!(options.demo);
    assert_eq!(options.color, ColorMode::Always);
    assert_eq!(options.journal_dir, PathBuf::from("/tmp/j"));
    assert_eq!(options.theme_path, PathBuf::from("/tmp/theme.toml"));
    assert_eq!(options.modules_dir, Some(PathBuf::from("/tmp/mods")));
    assert_eq!(options.page, Some(("appearance".into(), "themes".into())));
    assert_eq!(options.snapshot, Some((120, 40)));
    assert!(options.ascii);

    let default_size = parse(args(&["--snapshot", "--unicode"])).expect("snapshot default");
    assert_eq!(default_size.snapshot, Some((100, 30)));
    assert!(!default_size.ascii);
}

#[test]
fn rejects_invalid_values() {
    assert!(parse(args(&["--color", "neon"])).is_err());
    assert!(parse(args(&["--page", "themes"])).is_err());
    assert!(parse(args(&["--snapshot", "0x20"])).is_err());
    assert!(parse(args(&["--unknown"])).is_err());
}
