// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use crossterm::event::KeyCode;
use ratatui::layout::Rect;

use super::install_demo_modules;
use crate::app::App;
use crate::test_support::{buffer_rows, control_plane, key};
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
    assert!(
        app.navigation()
            .class("packages")
            .is_some_and(|class| class.disabled),
        "Software stays visible but disabled until RPX in 0.2.0"
    );
    let rows = app.navigation().rows();
    let disabled: Vec<&str> = rows
        .iter()
        .filter(|row| row.disabled)
        .map(|row| row.label.as_str())
        .collect();
    assert_eq!(disabled, vec!["Software", "Packages", "Repositories"]);
    for _ in 0..rows.len() {
        app.handle_key(key(KeyCode::Down));
        assert!(
            !rows[app.nav_cursor].disabled,
            "cursor skipped disabled row: {}",
            rows[app.nav_cursor].label
        );
    }
    let theme = DashboardTheme::default();
    let buf = crate::render::render_buffer(&mut app, 100, 32);
    let text_rows = buffer_rows(&buf, Rect::new(0, 0, 100, 32));
    let software_y = text_rows
        .iter()
        .position(|row| row.contains("Software"))
        .expect("Software row");
    let software_x = text_rows[software_y]
        .find("Software")
        .expect("Software label column") as u16;
    let disabled_cell = buf
        .cell((software_x, software_y as u16))
        .expect("disabled label cell");
    assert_eq!(
        disabled_cell.fg, theme.divider,
        "disabled labels use the tree colour"
    );
    let appearance_y = text_rows
        .iter()
        .position(|row| row.contains("Appearance"))
        .expect("Appearance row");
    let appearance_x = text_rows[appearance_y]
        .find("Appearance")
        .expect("Appearance label column") as u16;
    assert_eq!(
        buf.cell((appearance_x, appearance_y as u16))
            .expect("enabled label cell")
            .fg,
        theme.fg
    );
    let pages: Vec<(String, String)> = app
        .navigation()
        .categories
        .iter()
        .flat_map(|category| category.classes.iter())
        .filter(|class| !class.disabled)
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
    assert!(app.open_page("packages", "packages").is_err());
}
