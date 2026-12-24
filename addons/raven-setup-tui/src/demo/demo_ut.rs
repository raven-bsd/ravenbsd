// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::install_demo_modules;
use crate::app::App;
use crate::test_support::control_plane;
use crate::theme::DashboardTheme;
use crate::view::ClientCapabilities;

#[test]
fn demo_modules_populate_all_navigation_categories_and_open_cleanly() {
    let (mut plane, caller, _root, _theme) = control_plane("demo-nav");
    install_demo_modules(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    let titles: Vec<&str> = app
        .navigation()
        .categories
        .iter()
        .map(|category| category.title.as_str())
        .collect();
    for expected in [
        "System",
        "Network",
        "Security",
        "Hardware",
        "Storage",
        "Software",
        "Appearance",
    ] {
        assert!(
            titles.contains(&expected),
            "missing category {expected}: {titles:?}"
        );
    }
    assert!(app.navigation().page("appearance", "themes").is_some());
    assert!(app.navigation().page("system", "general").is_some());
    assert!(app.navigation().page("network", "interfaces").is_some());
    assert!(app.navigation().page("packages", "packages").is_some());
    let pages: Vec<(String, String)> = app
        .navigation()
        .categories
        .iter()
        .flat_map(|category| category.classes.iter())
        .flat_map(|class| {
            class
                .pages
                .iter()
                .map(|page| (class.id.clone(), page.id.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    for (class, page) in pages {
        app.open_page(&class, &page)
            .unwrap_or_else(|error| panic!("open {class}/{page}: {error}"));
    }
}
