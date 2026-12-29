// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use raven_setup::session::{View, ViewNode, ViewNodeKind};
use serde_json::json;

use super::{
    changed_field_surface, draw, focused_field_surface, render_buffer, render_help_keymap,
};
use crate::app::App;
use crate::test_support::{
    FixtureModule, buffer_rows, buffer_text, control_plane, key, mutation_capability,
    query_capability,
};
use crate::theme::DashboardTheme;
use crate::view::ClientCapabilities;
use ratatui_glamour::color::sample_gradient;

fn appearance_app() -> (App, std::path::PathBuf, std::path::PathBuf) {
    let (plane, caller, root, theme_path) = control_plane("render-appearance");
    let app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    (app, root, theme_path)
}

#[test]
fn appearance_page_renders_rtop_title_triangles_and_cached_widgets() {
    let (mut app, _root, _theme) = appearance_app();
    app.open_page("appearance", "themes").expect("open page");
    let width = 100;
    let height = 28;
    let buf = render_buffer(&mut app, width, height);
    let text = buffer_text(&buf, Rect::new(0, 0, width, height));
    for needle in [
        "Raven Setup",
        "Appearance",
        "Themes",
        "Theme",
        "Apply theme",
        "preview",
        "apply",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    assert!(
        rows[0].starts_with(" ⚙\u{e0b0}"),
        "title gear segment and separator: {}",
        rows[0]
    );
    assert!(
        !rows[0].contains('\u{e0b2}'),
        "old left triangle cap is replaced by gear section: {}",
        rows[0]
    );
    assert!(
        rows[0].contains('\u{e0b0}'),
        "title segment cap: {}",
        rows[0]
    );
    let rule_cells: Vec<_> = (0..width)
        .filter_map(|x| buf.cell((x, 0)).map(|cell| (cell.symbol(), cell.fg)))
        .filter(|(symbol, _)| *symbol == "─")
        .collect();
    assert!(!rule_cells.is_empty(), "title gradient rule missing");
    let first = rule_cells.first().expect("first rule cell").1;
    assert!(
        rule_cells.iter().any(|(_, color)| *color != first),
        "gradient rule should vary colour"
    );
}

#[test]
fn title_gear_turns_red_when_dirty_and_clears_on_apply_action() {
    let (mut app, _root, _theme) = appearance_app();
    let width = 100;
    let height = 28;
    let theme = *app.theme();
    let grey_bg = |buf: &Buffer| buf.cell((1, 0)).expect("gear cell").bg;

    let buf = render_buffer(&mut app, width, height);
    let title = buffer_rows(&buf, Rect::new(0, 0, width, 1))
        .into_iter()
        .next()
        .expect("title row");
    assert!(
        title.starts_with(" ⚙\u{e0b0}"),
        "title starts with gear section: {title}"
    );
    assert!(!title.contains('\u{e0b2}'), "no old left cap: {title}");
    assert_eq!(buf.cell((0, 0)).expect("gear slot").symbol(), " ");
    assert_eq!(buf.cell((1, 0)).expect("gear").symbol(), "⚙");
    assert_eq!(buf.cell((1, 0)).expect("gear").fg, theme.fg);
    let root_x = char_col(&title, "Raven Setup") as u16;
    let root_bg = buf.cell((root_x, 0)).expect("root crumb").bg;
    let clean_gear_bg = grey_bg(&buf);
    assert_ne!(clean_gear_bg, theme.error[2]);
    assert!(
        luminance(clean_gear_bg) < luminance(root_bg),
        "clean gear section is darker than Raven Setup: {clean_gear_bg:?} vs {root_bg:?}"
    );

    app.open_page("appearance", "themes").expect("open themes");
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Right));
    app.handle_key(key(KeyCode::Enter));
    assert!(app.active_page_dirty(), "changed field marks page dirty");
    let buf = render_buffer(&mut app, width, height);
    let dirty_gear = buf.cell((1, 0)).expect("dirty gear");
    assert_eq!(dirty_gear.symbol(), "⚙");
    assert_eq!(dirty_gear.bg, theme.error[2], "dirty gear is neon red");
    assert_eq!(dirty_gear.fg, theme.fg, "gear stays white");
    assert!(dirty_gear.modifier.contains(Modifier::BOLD));
    assert_eq!(
        buf.cell((2, 0)).expect("gear separator").symbol(),
        "\u{e0b0}",
        "gear section flows into Raven Setup with right triangle"
    );

    // The focused field is the choice; Tab moves to the Apply theme action.
    app.handle_key(key(KeyCode::Tab));
    let last_focus = match app.screen() {
        crate::app::Screen::Page(page) => page.focusables.get(page.focus).cloned(),
        _ => None,
    };
    assert_eq!(
        last_focus,
        Some(crate::app::FocusItem::Action("apply_theme".to_owned()))
    );
    app.handle_key(key(KeyCode::Enter));
    assert!(
        !app.active_page_dirty(),
        "Apply action clears active changes"
    );
    let buf = render_buffer(&mut app, width, height);
    let cleared_gear = buf.cell((1, 0)).expect("cleared gear");
    assert_eq!(
        cleared_gear.bg, clean_gear_bg,
        "gear returns to dark section"
    );
    assert_eq!(cleared_gear.fg, theme.fg);
    assert!(!cleared_gear.modifier.contains(Modifier::BOLD));
}

#[test]
fn dirty_page_is_bold_pink_in_tree_and_restores_after_escape() {
    let (mut app, _root, _theme) = appearance_app();
    let width = 100;
    let height = 28;
    let theme = *app.theme();
    app.open_page("appearance", "themes").expect("open themes");
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Right));
    app.handle_key(key(KeyCode::Enter));
    assert!(app.active_page_dirty());

    app.handle_key(key(KeyCode::Esc));
    assert!(matches!(app.screen(), crate::app::Screen::Browser));
    assert!(
        app.dirty_pages
            .contains_key(&("appearance".to_owned(), "themes".to_owned())),
        "dirty page is remembered in the general map"
    );
    let buf = render_buffer(&mut app, width, height);
    let nav_width = (width / 4).clamp(26, 34) as usize;
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let (row_y, row) = rows
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, row)| {
            let sidebar: String = row.chars().take(nav_width).collect();
            sidebar.contains("Themes")
        })
        .expect("Themes tree row");
    let label_x = char_col(row, "Themes") as u16;
    assert!(usize::from(label_x) < nav_width);
    let label = buf.cell((label_x, row_y as u16)).expect("tree label cell");
    assert_eq!(label.fg, theme.error[2], "dirty tree label is pink/red");
    assert!(
        label.modifier.contains(Modifier::BOLD),
        "dirty tree label is bold"
    );
    let browser_gear_bg = buf.cell((1, 0)).expect("browser gear").bg;
    let root_x = char_col(&rows[0], "Raven Setup") as u16;
    let root_bg = buf.cell((root_x, 0)).expect("root crumb").bg;
    assert_ne!(browser_gear_bg, theme.error[2], "browser gear is not red");
    assert!(
        luminance(browser_gear_bg) < luminance(root_bg),
        "browser gear stays on the dark neutral section"
    );

    // Reopening restores the parked dirty draft and turns the gear red again.
    app.open_page("appearance", "themes")
        .expect("reopen themes");
    assert!(app.active_page_dirty());
    match app.screen() {
        crate::app::Screen::Page(page) => {
            assert_eq!(
                page.fields["theme_choice"].control.choice_value(),
                "mono",
                "parked draft value is restored"
            );
        }
        _ => panic!("expected restored page"),
    }
    let buf = render_buffer(&mut app, width, height);
    assert_eq!(buf.cell((1, 0)).expect("gear").bg, theme.error[2]);

    // Apply action clears both the gear and the parked draft entry.
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Enter));
    assert!(!app.active_page_dirty());
    let buf = render_buffer(&mut app, width, height);
    assert_ne!(buf.cell((1, 0)).expect("gear").bg, theme.error[2]);
    app.handle_key(key(KeyCode::Esc));
    assert!(matches!(app.screen(), crate::app::Screen::Browser));
    assert!(app.dirty_pages.is_empty());
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let (row_y, row) = rows
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, row)| {
            let sidebar: String = row.chars().take(nav_width).collect();
            sidebar.contains("Themes")
        })
        .expect("Themes tree row");
    let label_x = char_col(row, "Themes") as u16;
    let label = buf.cell((label_x, row_y as u16)).expect("tree label cell");
    assert_ne!(
        label.fg, theme.error[2],
        "applied page tree row clears pink"
    );
    assert!(!label.modifier.contains(Modifier::BOLD));
}

#[test]
fn changed_fields_get_tinted_background_and_restore_clears_it() {
    let (mut app, _root, _theme) = appearance_app();
    let width = 100;
    let height = 28;
    let theme = *app.theme();
    let tint = changed_field_surface(theme);
    assert_ne!(tint, theme.surface);
    app.open_page("appearance", "themes").expect("themes");
    let content_x = (width / 4).clamp(26, 34) + 2;

    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let preset_y = rows
        .iter()
        .position(|row| row.contains("Preset"))
        .expect("preset row") as u16;
    let preset_x = char_col(&rows[preset_y as usize], "Preset") as u16;
    assert_eq!(
        buf.cell((preset_x, preset_y)).expect("clean preset").bg,
        theme.surface,
        "clean field uses the page surface"
    );

    // Change the choice field: its whole row gets the tinted background.
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Right));
    assert!(app.active_page_dirty());
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let preset_y = rows
        .iter()
        .position(|row| row.contains("Preset"))
        .expect("preset row") as u16;
    let preset_x = char_col(&rows[preset_y as usize], "Preset") as u16;
    for x in [preset_x, content_x + 1, width - 4] {
        assert_eq!(
            buf.cell((x, preset_y)).expect("tinted cell").bg,
            tint,
            "changed field row should be tinted at x={x}"
        );
    }
    let label = buf
        .cell((preset_x, preset_y))
        .expect("focused changed label");
    assert_eq!(label.fg, theme.primary);
    assert!(label.modifier.contains(Modifier::BOLD));
    let hostname_y = rows
        .iter()
        .position(|row| row.contains("Theme name"))
        .expect("theme name row") as u16;
    let hostname_x = char_col(&rows[hostname_y as usize], "Theme name") as u16;
    assert_eq!(
        buf.cell((hostname_x, hostname_y))
            .expect("unchanged field")
            .bg,
        theme.surface,
        "unchanged field keeps page surface"
    );

    // Restoring the original choice clears both dirty state and highlight.
    app.handle_key(key(KeyCode::Left));
    assert!(!app.active_page_dirty());
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let preset_y = rows
        .iter()
        .position(|row| row.contains("Preset"))
        .expect("preset row") as u16;
    let preset_x = char_col(&rows[preset_y as usize], "Preset") as u16;
    assert_eq!(
        buf.cell((preset_x, preset_y)).expect("restored preset").bg,
        focused_field_surface(theme),
        "restored focused field keeps the focus highlight, not the changed tint"
    );

    // Parked dirty page restores the tint when reopened.
    app.handle_key(key(KeyCode::Right));
    app.handle_key(key(KeyCode::Esc));
    assert!(matches!(app.screen(), crate::app::Screen::Browser));
    app.open_page("appearance", "themes").expect("reopen");
    assert!(app.active_page_dirty());
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let preset_y = rows
        .iter()
        .position(|row| row.contains("Preset"))
        .expect("preset row") as u16;
    let preset_x = char_col(&rows[preset_y as usize], "Preset") as u16;
    assert_eq!(
        buf.cell((preset_x, preset_y))
            .expect("restored dirty preset")
            .bg,
        tint
    );
}

#[test]
fn changed_text_and_checkbox_fields_highlight_and_revert_cleanly() {
    let (mut app, _root, _theme) = demo_app();
    let width = 100;
    let height = 30;
    let theme = *app.theme();
    let tint = changed_field_surface(theme);
    app.open_page("system", "general").expect("general");
    let content_x = (width / 4).clamp(26, 34) + 2;

    app.handle_key(key(KeyCode::Char('x')));
    assert!(app.active_page_dirty());
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let host_y = rows
        .iter()
        .position(|row| row.contains("Hostname"))
        .expect("hostname row") as u16;
    let host_x = char_col(&rows[host_y as usize], "Hostname") as u16;
    for x in [host_x, content_x + 1, width - 4] {
        assert_eq!(
            buf.cell((x, host_y)).expect("changed text cell").bg,
            tint,
            "changed text field row should be tinted at x={x}"
        );
    }
    app.handle_key(key(KeyCode::Backspace));
    assert!(!app.active_page_dirty(), "erasing restores text field");
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let host_y = rows
        .iter()
        .position(|row| row.contains("Hostname"))
        .expect("hostname row") as u16;
    let host_x = char_col(&rows[host_y as usize], "Hostname") as u16;
    assert_eq!(
        buf.cell((host_x, host_y)).expect("restored text cell").bg,
        focused_field_surface(theme),
        "restored focused field keeps the focus highlight, not the changed tint"
    );

    // Move from Hostname -> Timezone -> Enable SSH and toggle the checkbox.
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(app.active_page_dirty());
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let ssh_y = rows
        .iter()
        .position(|row| row.contains("Enable SSH"))
        .expect("ssh row") as u16;
    let ssh_x = char_col(&rows[ssh_y as usize], "Enable SSH") as u16;
    assert_eq!(buf.cell((ssh_x, ssh_y)).expect("changed checkbox").bg, tint);
    assert_eq!(
        buf.cell((width - 4, ssh_y))
            .expect("checkbox trailing cell")
            .bg,
        tint
    );
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(!app.active_page_dirty(), "toggling back restores checkbox");
}

#[test]
fn appearance_theme_picker_is_a_list_not_radios() {
    let (mut app, _root, _theme) = appearance_app();
    app.open_page("appearance", "themes").expect("themes");
    let width = 100;
    let height = 32;
    let buf = render_buffer(&mut app, width, height);
    let text = buffer_rows(&buf, Rect::new(0, 0, width, height)).join("\n");
    for needle in [
        "Preset",
        "▸ ravenbsd",
        "mono",
        "classic",
        "raven-violet",
        "dracula",
        "nord",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    assert!(
        !text.contains('▣') && !text.contains('☐'),
        "theme picker must not render radio glyphs:\n{text}"
    );
    // Up/Down changes the selected list entry without moving focus.
    app.handle_key(key(KeyCode::Down));
    {
        let crate::app::Screen::Page(page) = app.screen() else {
            panic!("expected page");
        };
        assert_eq!(
            page.focusables.get(page.focus),
            Some(&crate::app::FocusItem::Field("theme_choice".to_owned()))
        );
    }
    app.handle_key(key(KeyCode::Down));
    {
        let crate::app::Screen::Page(page) = app.screen() else {
            panic!("expected page");
        };
        assert_eq!(page.fields["theme_choice"].control.choice_value(), "mono");
    }
    app.handle_key(key(KeyCode::Up));
    {
        let crate::app::Screen::Page(page) = app.screen() else {
            panic!("expected page");
        };
        assert_eq!(
            page.fields["theme_choice"].control.choice_value(),
            "ravenbsd"
        );
    }
}

#[test]
fn radios_and_checkboxes_use_square_glyphs() {
    let (mut app, _root, _theme) = demo_app();
    app.open_page("system", "general").expect("open general");
    let width = 100;
    let height = 30;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let text = rows.join("\n");
    assert!(
        text.contains("▣"),
        "selected radio uses solid-square glyph: {text}"
    );
    assert!(
        text.contains("☐"),
        "unselected radio uses empty square: {text}"
    );
    assert!(
        text.contains("☑"),
        "checked checkbox uses ticked square: {text}"
    );
    assert!(
        !text.contains("⦿") && !text.contains("◯"),
        "old radio glyphs gone"
    );
    let timezone_index = rows
        .iter()
        .position(|row| row.contains("Timezone"))
        .expect("timezone row");
    assert!(rows[timezone_index].contains('▣'), "{timezone_index}");
    assert!(
        rows[timezone_index + 1].contains('☐') || rows[timezone_index + 2].contains('☐'),
        "unselected timezone radio uses empty square"
    );
    let ssh = rows
        .iter()
        .find(|row| row.contains("Enable SSH"))
        .expect("ssh row");
    assert!(ssh.contains('☑'), "{ssh}");

    // Toggle Enable SSH: Hostname -> Timezone -> Enable SSH, then Space.
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Char(' ')));
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let ssh = rows
        .iter()
        .find(|row| row.contains("Enable SSH"))
        .expect("ssh row");
    assert!(ssh.contains('☐') && !ssh.contains('☑'), "{ssh}");
}

fn demo_app() -> (App, std::path::PathBuf, std::path::PathBuf) {
    let (mut plane, caller, root, theme_path) = control_plane("render-demo");
    crate::demo::install_demo_modules(&mut plane);
    let app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    (app, root, theme_path)
}

fn char_col(row: &str, needle: &str) -> usize {
    let byte = row.find(needle).expect("needle");
    row[..byte].chars().count()
}

#[test]
fn too_small_terminal_shows_popup_and_hides_layout_until_resized() {
    let (mut app, _root, _theme) = appearance_app();
    app.open_page("appearance", "themes").expect("open page");
    let buf = render_buffer(&mut app, 72, 20);
    let text = buffer_text(&buf, Rect::new(0, 0, 72, 20));
    for needle in ["Terminal is too small", "80x20", "72x20", "╭", "╮"] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    for hidden in ["Raven Setup", "RavenBSD", "Apply theme"] {
        assert!(
            !text.contains(hidden),
            "too-small still shows `{hidden}`:\n{text}"
        );
    }
    // Resizing back restores the same page state, still horizontal.
    let buf = render_buffer(&mut app, 80, 20);
    let text = buffer_text(&buf, Rect::new(0, 0, 80, 20));
    for needle in [
        "Raven Setup",
        "RavenBSD",
        "Appearance",
        "Themes",
        "Apply theme",
    ] {
        assert!(
            text.contains(needle),
            "missing `{needle}` after resize:\n{text}"
        );
    }
}

#[test]
fn plain_ascii_layout_keeps_horizontal_sidebar_and_content() {
    let (plane, caller, _root, _theme) = control_plane("render-ascii");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::plain(),
    )
    .with_ascii(true);
    app.open_page("appearance", "themes").expect("open page");
    let width = 80;
    let height = 20;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    assert!(
        rows[0].starts_with(" *>"),
        "ascii gear segment: {}",
        rows[0]
    );
    assert!(rows[0].contains('>'), "ascii segment cap: {}", rows[0]);
    assert!(!rows[0].contains('⚙'), "no unicode gear in ascii");
    assert!(!rows[0].contains('\u{e0b2}'), "no unicode cap in ascii");
    let text = buffer_text(&buf, Rect::new(0, 0, width, height));
    assert!(text.contains("RavenBSD"), "{text}");
    assert!(!text.contains("Navigation"), "{text}");
    assert!(text.contains("Themes"), "{text}");
    assert!(text.contains("Apply theme"), "{text}");
    assert!(!text.contains("Terminal is too small"), "{text}");
}

#[test]
fn sidebar_uses_inset_surface_always_visible_scrollbar_and_label_only_selection() {
    let (mut app, _root, _theme) = demo_app();
    let theme = *app.theme();
    let width = 100;
    let height = 28;
    let buf = render_buffer(&mut app, width, height);
    let nav_width = (width / 4).clamp(26, 34);
    let sidebar_bg = ratatui_glamour::color::lerp_color(theme.surface, theme.fg, 0.06);
    assert_eq!(
        buf.cell((0, 1)).expect("sidebar cell").bg,
        sidebar_bg,
        "sidebar has a lighter surface"
    );
    assert_eq!(
        buf.cell((nav_width + 2, 1)).expect("content cell").bg,
        theme.surface,
        "content keeps the base surface"
    );
    assert_eq!(
        buf.cell((nav_width, 1)).expect("gap cell").symbol(),
        " ",
        "no divider border between sidebar and content"
    );
    let body_bottom = height - 1;
    let scrollbar: Vec<String> = (1..body_bottom)
        .filter_map(|y| {
            buf.cell((nav_width - 1, y))
                .map(|cell| cell.symbol().to_owned())
        })
        .collect();
    assert!(
        scrollbar
            .iter()
            .any(|symbol| symbol == "┃" || symbol == "│"),
        "scrollbar must always be visible: {scrollbar:?}"
    );
    let sidebar_rows: Vec<String> = (1..3)
        .map(|y| {
            (0..nav_width)
                .filter_map(|x| buf.cell((x, y)).map(|cell| cell.symbol().to_owned()))
                .collect::<String>()
        })
        .collect();
    assert!(
        !sidebar_rows[0].contains("Navigation"),
        "no Navigation heading: {sidebar_rows:?}"
    );
    assert!(
        sidebar_rows[1].contains("RavenBSD"),
        "sidebar root is RavenBSD: {sidebar_rows:?}"
    );
    // Root matches branch colour and is not bold.
    let root = buf.cell((1, 2)).expect("root cell");
    let branch = buf.cell((1, 3)).expect("branch cell");
    assert_eq!(root.symbol(), "R");
    assert_eq!(root.fg, branch.fg, "root uses the branch colour");
    assert!(!root.modifier.contains(Modifier::BOLD), "root is not bold");
    // First tree row is the selected `Appearance` category: `├─ Appearance`.
    let label = buf.cell((4, 3)).expect("label cell");
    let tree_selection = ratatui_glamour::color::lerp_color(sidebar_bg, theme.fg, 0.12);
    assert_eq!(branch.symbol(), "├");
    assert_eq!(branch.bg, sidebar_bg, "branch keeps sidebar background");
    assert_eq!(label.symbol(), "A");
    assert_eq!(
        label.bg, tree_selection,
        "only the label is selected with the lighter tree highlight"
    );
    assert!(
        luminance(label.bg) > luminance(theme.selected),
        "tree cursor highlight is lighter than the shared selection colour"
    );
}

fn luminance(color: Color) -> f32 {
    let (r, g, b) = ratatui_glamour::color::color_to_rgb(color);
    0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)
}

#[test]
fn lists_use_spaced_diamond_bullets() {
    let (mut app, _root, _theme) = demo_app();
    app.nav_cursor = app
        .navigation()
        .rows()
        .iter()
        .position(|row| row.label == "System")
        .expect("System category");
    let width = 100;
    let height = 26;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let content_x = ((width / 4).clamp(26, 34) + 2) as usize;
    let content: Vec<String> = rows
        .iter()
        .map(|row| row.chars().skip(content_x).collect())
        .collect();
    let text = content.join("\n");
    assert!(text.contains("◆ General"), "{text}");
    assert!(text.contains("◆ Advanced"), "{text}");
    assert!(!text.contains("•General"), "no glued round bullet: {text}");

    app.open_page("storage", "filesystems")
        .expect("open filesystems");
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let content = rows
        .iter()
        .map(|row| row.chars().skip(content_x).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(content.contains("◆ /  ufs  rw"), "{content}");
    assert!(content.contains("◆ /tmp  tmpfs  rw"), "{content}");
    assert!(!content.contains("• /"), "old round bullet gone: {content}");
}

#[test]
fn title_breadcrumb_uses_colored_powerline_segments() {
    let (mut app, _root, _theme) = demo_app();
    app.open_page("system", "advanced").expect("open advanced");
    let width = 100;
    let buf = render_buffer(&mut app, width, 26);
    let title = buffer_rows(&buf, Rect::new(0, 0, width, 1))
        .into_iter()
        .next()
        .expect("title row");
    for needle in ["Raven Setup", "System", "Advanced", "Release profile"] {
        assert!(
            needle_in_row(&title, needle),
            "missing `{needle}` in title: {title}"
        );
    }
    assert!(
        !title.contains(" > "),
        "no literal > crumb separator: {title}"
    );
    assert!(
        title.matches('\u{e0b0}').count() >= 4,
        "powerline separators between crumbs: {title}"
    );
    let root_x = char_col(&title, "Raven Setup") as u16;
    let system_x = char_col(&title, "System") as u16;
    let advanced_x = char_col(&title, "Advanced") as u16;
    let section_x = char_col(&title, "Release profile") as u16;
    let root_bg = buf.cell((root_x, 0)).expect("root").bg;
    let system_bg = buf.cell((system_x, 0)).expect("system").bg;
    let advanced_bg = buf.cell((advanced_x, 0)).expect("advanced").bg;
    let section_bg = buf.cell((section_x, 0)).expect("section").bg;
    assert_eq!(
        section_bg,
        app.theme().processing[2],
        "rightmost crumb keeps the Raven Setup colour"
    );
    assert!(
        luminance(root_bg) < luminance(system_bg),
        "{root_bg:?} {system_bg:?}"
    );
    assert!(
        luminance(system_bg) < luminance(advanced_bg),
        "{system_bg:?} {advanced_bg:?}"
    );
    assert!(
        luminance(advanced_bg) < luminance(section_bg),
        "{advanced_bg:?} {section_bg:?}"
    );

    app.open_page("system", "general").expect("open general");
    let buf = render_buffer(&mut app, width, 26);
    let title = buffer_rows(&buf, Rect::new(0, 0, width, 1))
        .into_iter()
        .next()
        .expect("title row");
    for needle in ["Raven Setup", "System", "General"] {
        assert!(needle_in_row(&title, needle), "missing `{needle}`: {title}");
    }
    assert_eq!(
        title.matches("System").count(),
        1,
        "no duplicate crumb: {title}"
    );
    assert!(!title.contains(" > "), "{title}");
}

fn needle_in_row(row: &str, needle: &str) -> bool {
    row.contains(needle)
}

#[test]
fn panel_actions_and_discard_are_bottom_left_aligned_with_title() {
    let (mut app, _root, _theme) = appearance_app();
    let width = 100;
    let height = 22;
    let theme = *app.theme();
    app.open_page("appearance", "themes").expect("themes");
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let content_x = (width / 4).clamp(26, 34) + 2;
    let action_row = height - 3;
    let label = &rows[action_row as usize];
    assert!(label.contains("Apply theme"), "{label}");
    assert!(label.contains("Discard"), "{label}");
    assert!(
        rows.iter()
            .take(action_row as usize)
            .all(|row| !row.contains("Apply theme") && !row.contains("Discard")),
        "panel buttons are not inline in the form"
    );
    let below: String = rows[(height - 2) as usize]
        .chars()
        .skip(content_x as usize)
        .collect();
    assert!(
        below.trim().is_empty(),
        "one empty line below the button row"
    );
    assert_eq!(
        buf.cell((content_x + 1, action_row))
            .expect("action left edge")
            .bg,
        theme.divider,
        "action row starts at the panel title column"
    );
    let title_y = rows
        .iter()
        .position(|row| row.contains("Themes //"))
        .expect("form title");
    let title: String = rows[title_y].chars().skip(content_x as usize).collect();
    assert_eq!(
        title.find("Themes"),
        Some(1),
        "title text starts at the same column as content and button labels: {title:?}"
    );
}

#[test]
fn page_actions_are_pinned_bottom_left_while_body_scrolls() {
    let schema = json!({"type":"object","properties":{}});
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        vec![query_capability("fixture.status", schema)],
        json!({}),
        |_draft, _page| {
            let mut nodes: Vec<ViewNode> = (0..30)
                .map(|index| ViewNode {
                    id: format!("row{index}"),
                    kind: ViewNodeKind::ReadOnly,
                    label: Some(format!("Field {index}")),
                    title: None,
                    help: None,
                    value: Some(json!(index)),
                    children: Vec::new(),
                    action: None,
                    fallback: None,
                    required: None,
                    accessibility: None,
                    extensions: BTreeMap::new(),
                })
                .collect();
            let mut action = ViewNode {
                id: "apply_all".to_owned(),
                kind: ViewNodeKind::Action,
                label: Some("Apply changes".to_owned()),
                title: None,
                help: None,
                value: Some(json!(null)),
                children: Vec::new(),
                action: Some(raven_setup::session::ActionBinding {
                    capability: "fixture.status".to_owned(),
                    arguments: None,
                }),
                fallback: None,
                required: None,
                accessibility: None,
                extensions: BTreeMap::new(),
            };
            action.title = None;
            nodes.push(action);
            View {
                title: Some("Main".to_owned()),
                nodes,
            }
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("render-pinned-actions");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    let width = 100;
    let height = 20;
    let action_y = height - 3;
    let content_x = (width / 4).clamp(26, 34) + 2;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    assert!(rows[action_y as usize].contains("Apply changes"));
    assert!(
        rows[action_y as usize].contains("Discard"),
        "generic Discard button accompanies view actions"
    );
    assert!(
        rows.iter()
            .skip(1)
            .take(action_y as usize - 1)
            .all(|row| !row.contains("Apply changes")),
        "action is not inline in body"
    );
    let blank_below: String = rows[(action_y + 1) as usize]
        .chars()
        .skip(content_x as usize)
        .collect();
    assert!(
        blank_below.trim().is_empty(),
        "one empty line below the button row: {blank_below:?}"
    );
    let theme = *app.theme();
    assert_eq!(
        buf.cell((content_x + 1, action_y))
            .expect("pinned button left edge")
            .bg,
        theme.primary,
        "focused action button starts at the title column"
    );
    app.handle_key(key(KeyCode::PageDown));
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    assert!(
        rows[action_y as usize].contains("Apply changes"),
        "action bar stays pinned after scrolling: {rows:#?}"
    );
    assert!(
        rows[action_y as usize].contains("Discard"),
        "Discard stays pinned after scrolling"
    );
    assert!(
        !rows[1..action_y as usize]
            .iter()
            .any(|row| row.contains("Field 0")),
        "body scrolled while action bar stayed pinned"
    );
}

#[test]
fn field_hints_are_always_visible_in_the_same_muted_color() {
    let schema = json!({
        "type": "object",
        "properties": {
            "one": {"type": "string"},
            "two": {"type": "string"}
        }
    });
    let capabilities = vec![
        query_capability("fixture.status", json!({"type":"object","properties":{}})),
        mutation_capability(
            "fixture.set",
            schema,
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        ),
    ];
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        capabilities,
        json!({"one": "alpha", "two": "beta"}),
        |draft, _page| {
            let field = |id: &str, label: &str, help: &str| ViewNode {
                id: id.to_owned(),
                kind: ViewNodeKind::Text,
                label: Some(label.to_owned()),
                title: None,
                help: Some(help.to_owned()),
                value: Some(draft.get(id).cloned().unwrap_or(json!(""))),
                children: Vec::new(),
                action: None,
                fallback: None,
                required: None,
                accessibility: None,
                extensions: BTreeMap::from([(
                    crate::view::BINDING_EXTENSION.to_owned(),
                    json!({"capability": "fixture.set", "argument": id}),
                )]),
            };
            View {
                title: Some("Main".to_owned()),
                nodes: vec![
                    field("one", "One", "First field hint"),
                    field("two", "Two", "Second field hint"),
                ],
            }
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("render-field-hints");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    let width = 100;
    let height = 20;
    let theme = *app.theme();
    let assert_hints = |app: &mut App| {
        let buf = render_buffer(app, width, height);
        let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
        for hint in ["First field hint", "Second field hint"] {
            let y = rows
                .iter()
                .position(|row| row.contains(hint))
                .unwrap_or_else(|| panic!("missing hint `{hint}`:\n{}", rows.join("\n")));
            let x = char_col(&rows[y], hint) as u16;
            assert_eq!(
                buf.cell((x, y as u16)).expect("hint cell").fg,
                theme.muted,
                "hint `{hint}` must use muted color"
            );
        }
    };
    // First field is focused; both hints are rendered identically.
    assert_hints(&mut app);
    app.handle_key(key(KeyCode::Tab));
    // Second field is focused; both hints remain visible with the same color.
    assert_hints(&mut app);
}

#[test]
fn focused_text_field_has_visible_cursor_block_and_background_highlight() {
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        Vec::new(),
        json!({}),
        |_draft, _page| View {
            title: Some("Main".to_owned()),
            nodes: vec![
                raven_setup::sdk::view::text_node("first", "First", json!("abc")).expect("node"),
                raven_setup::sdk::view::text_node("second", "Second", json!("xyz")).expect("node"),
            ],
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("render-focused-input");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    let theme = *app.theme();
    let width = 100;
    let height = 24;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let first_y = rows
        .iter()
        .position(|row| row.contains("abc"))
        .expect("first field row") as u16;
    let cursor = (0..width)
        .filter_map(|x| buf.cell((x, first_y)).map(|cell| (x, cell)))
        .find(|(_, cell)| cell.modifier.contains(Modifier::REVERSED))
        .expect("visible virtual cursor cell");
    assert_eq!(
        cursor.1.fg, theme.primary,
        "reversed cursor must use primary as its effective background"
    );
    assert_ne!(
        cursor.1.bg, theme.surface,
        "cursor cell must be drawn over the focused field highlight"
    );
    let abc_x = rows[first_y as usize].find("abc").expect("abc") as u16;
    let text_cell = buf.cell((abc_x, first_y)).expect("text cell");
    assert_ne!(
        text_cell.bg, theme.surface,
        "focused string field must have a visible background highlight"
    );

    app.handle_key(key(KeyCode::Tab));
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let first_y = rows
        .iter()
        .position(|row| row.contains("abc"))
        .expect("first field row after blur") as u16;
    let second_y = rows
        .iter()
        .position(|row| row.contains("xyz"))
        .expect("second field row") as u16;
    let abc_x = rows[first_y as usize].find("abc").expect("abc") as u16;
    assert_eq!(
        buf.cell((abc_x, first_y)).expect("blurred text").bg,
        theme.surface,
        "unfocused field loses the focus highlight"
    );
    let xyz_x = rows[second_y as usize].find("xyz").expect("xyz") as u16;
    assert_ne!(
        buf.cell((xyz_x, second_y)).expect("focused text").bg,
        theme.surface,
        "newly focused field gets the highlight"
    );
    assert!(
        (0..width).any(|x| buf
            .cell((x, second_y))
            .is_some_and(|cell| cell.modifier.contains(Modifier::REVERSED))),
        "cursor moves with focus"
    );
}

#[test]
fn read_only_values_wrap_under_the_value_column() {
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        vec![query_capability(
            "fixture.status",
            json!({"type":"object","properties":{}}),
        )],
        json!({}),
        |_draft, _page| {
            let read_only = ViewNode {
                id: "long_value".to_owned(),
                kind: ViewNodeKind::ReadOnly,
                label: Some("Long value".to_owned()),
                title: None,
                help: None,
                value: Some(json!(
                    "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau"
                )),
                children: Vec::new(),
                action: None,
                fallback: None,
                required: None,
                accessibility: None,
                extensions: BTreeMap::new(),
            };
            let section = ViewNode {
                id: "section".to_owned(),
                kind: ViewNodeKind::Section,
                label: None,
                title: Some("Overview".to_owned()),
                help: None,
                value: None,
                children: vec![read_only],
                action: None,
                fallback: None,
                required: None,
                accessibility: None,
                extensions: BTreeMap::new(),
            };
            View {
                title: Some("Main".to_owned()),
                nodes: vec![section],
            }
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("render-read-only-wrap");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    match app.screen() {
        crate::app::Screen::Page(page) => {
            assert!(
                !page.focusables.iter().any(
                    |item| matches!(item, crate::app::FocusItem::Field(id) if id == "long_value")
                ),
                "read-only rows are not focusable fields"
            );
        }
        _ => panic!("expected page"),
    }
    let width = 100;
    let height = 20;
    let buf = render_buffer(&mut app, width, height);
    let text = buffer_text(&buf, Rect::new(0, 0, width, height));
    for needle in ["Overview", "Long value", "alpha beta", "sigma tau"] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let lines: Vec<_> = rows
        .iter()
        .filter(|row| row.contains("alpha") || row.contains("sigma tau"))
        .collect();
    assert!(
        lines.len() >= 2,
        "long read-only value should wrap across rows: {rows:#?}"
    );
}

#[test]
fn schema_submit_button_is_bottom_left_in_panel() {
    let (mut app, _root, _theme) = appearance_app();
    app.open_page("appearance", "themes").expect("themes");
    app.open_schema_form("themes.set").expect("schema form");
    let width = 100;
    let height = 30;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let top = rows
        .iter()
        .position(|row| row.contains('╭') && row.contains('╮'))
        .expect("schema top border");
    let bottom = rows
        .iter()
        .rposition(|row| row.contains('╰') && row.contains('╯'))
        .expect("schema bottom border");
    let submit_row = bottom - 2;
    assert!(rows[submit_row].contains("Submit"), "{rows:#?}");
    let top_chars: Vec<char> = rows[top].chars().collect();
    let left = top_chars
        .iter()
        .position(|character| *character == '╭')
        .expect("left border");
    let right = top_chars
        .iter()
        .rposition(|character| *character == '╮')
        .expect("right border");
    let interior =
        |row: &str| -> String { row.chars().skip(left + 1).take(right - left - 1).collect() };
    assert!(
        interior(&rows[bottom - 1]).trim().is_empty(),
        "one empty line below Submit: {rows:#?}"
    );
    let theme = *app.theme();
    assert_eq!(
        buf.cell(((left + 2) as u16, submit_row as u16))
            .expect("submit left edge")
            .bg,
        theme.divider,
        "Submit starts at the title column"
    );
    let submit_x = char_col(&rows[submit_row], "Submit") as u16;
    assert!(submit_x < right as u16 / 2, "submit is left-aligned");
}

#[test]
fn apply_all_popup_has_bottom_left_apply_cancel_buttons_and_focus() {
    let (mut app, _root, _theme) = appearance_app();
    let width = 100;
    let height = 30;
    let theme = *app.theme();
    app.open_page("appearance", "themes").expect("themes");
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Right));
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Char('a')));
    assert!(matches!(
        app.overlay(),
        Some(crate::app::Overlay::ApplyAll(_))
    ));

    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let bottom = rows
        .iter()
        .rposition(|row| row.contains('╰') && row.contains('╯'))
        .expect("popup bottom border");
    let button_row = bottom - 2;
    assert!(
        rows[button_row].contains("Apply") && rows[button_row].contains("Cancel"),
        "buttons pinned inside popup bottom: {rows:#?}"
    );
    let top = rows
        .iter()
        .position(|row| row.contains('╭') && row.contains('╮'))
        .expect("popup top border");
    let top_chars: Vec<char> = rows[top].chars().collect();
    let left = top_chars
        .iter()
        .position(|character| *character == '╭')
        .expect("left border");
    let right = top_chars
        .iter()
        .rposition(|character| *character == '╮')
        .expect("right border");
    let interior =
        |row: &str| -> String { row.chars().skip(left + 1).take(right - left - 1).collect() };
    assert!(
        interior(&rows[bottom - 1]).trim().is_empty(),
        "one empty line below popup buttons: {rows:#?}"
    );
    let apply_x = char_col(&rows[button_row], "Apply") as u16;
    let cancel_x = char_col(&rows[button_row], "Cancel") as u16;
    assert_eq!(
        buf.cell(((left + 2) as u16, button_row as u16))
            .expect("apply left edge")
            .bg,
        theme.divider,
        "tree focus leaves buttons unselected"
    );
    assert_eq!(
        buf.cell((apply_x, button_row as u16)).expect("apply").bg,
        theme.divider
    );
    assert_eq!(
        buf.cell((cancel_x, button_row as u16)).expect("cancel").bg,
        theme.divider
    );
    assert_ne!(
        buf.cell(((right - 2) as u16, button_row as u16))
            .expect("right side")
            .bg,
        theme.divider,
        "buttons are left-aligned, not right-aligned"
    );

    // Tab focuses Apply; Tab again focuses Cancel.
    app.handle_key(key(KeyCode::Tab));
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let apply_x = char_col(&rows[button_row], "Apply") as u16;
    let cancel_x = char_col(&rows[button_row], "Cancel") as u16;
    assert_eq!(
        buf.cell((apply_x, button_row as u16))
            .expect("focused apply")
            .bg,
        theme.primary
    );
    assert_eq!(
        buf.cell((cancel_x, button_row as u16))
            .expect("unfocused cancel")
            .bg,
        theme.divider
    );
    app.handle_key(key(KeyCode::Tab));
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let cancel_x = char_col(&rows[button_row], "Cancel") as u16;
    assert_eq!(
        buf.cell((cancel_x, button_row as u16))
            .expect("focused cancel")
            .bg,
        theme.primary
    );
    // Activating Cancel closes popup and preserves dirty state.
    app.handle_key(key(KeyCode::Enter));
    assert!(app.overlay().is_none());
    assert!(app.active_page_dirty());

    // Re-open, Tab to Apply, Enter confirms apply.
    app.handle_key(key(KeyCode::Char('a')));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(
        app.overlay(),
        Some(crate::app::Overlay::TransactionDetail(summary))
            if summary.state == raven_setup::transaction::TransactionState::Committed
    ));
    assert!(!app.active_page_dirty());
}

#[test]
fn network_page_is_spaced_aligned_and_has_unique_headings() {
    let (mut app, _root, _theme) = demo_app();
    app.open_page("network", "interfaces")
        .expect("open interfaces");
    let width = 100;
    let height = 32;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let nav_width = (width / 4).clamp(26, 34);
    let content_x = (nav_width + 3) as usize;
    let content_rows: Vec<String> = rows
        .iter()
        .skip(1)
        .take(height as usize - 2)
        .map(|row| {
            let chars: String = row.chars().skip(content_x).collect();
            chars.trim_end().to_owned()
        })
        .collect();
    let content_text = content_rows.join("\n");
    let title_y = content_rows
        .iter()
        .position(|row| row.contains("Interfaces") && row.contains('/'))
        .expect("form title");
    assert!(
        content_rows[title_y - 1].trim().is_empty(),
        "blank line before title"
    );
    assert_eq!(title_y, 1, "one empty line at top before the form title");
    assert_eq!(
        content_text.matches("Interfaces").count(),
        1,
        "form title appears once:\n{content_text}"
    );
    let title_slashes: Vec<Color> = (0..width)
        .filter_map(|x| buf.cell((x, 1 + title_y as u16)))
        .filter(|cell| cell.symbol() == "/")
        .map(|cell| cell.fg)
        .collect();
    assert!(
        title_slashes.len() > 10,
        "dashed glamour title fill missing"
    );
    assert!(
        luminance(*title_slashes.first().expect("first slash"))
            > luminance(*title_slashes.last().expect("last slash")),
        "form title gradient runs lighter to darker: {title_slashes:?}"
    );
    assert!(content_text.contains("Addressing"), "{content_text}");
    assert!(content_text.contains("DHCP"), "{content_text}");
    assert!(content_text.contains("STATIC"), "{content_text}");
    assert!(!content_text.contains("dhcp"), "{content_text}");
    assert!(!content_text.contains("static"), "{content_text}");

    let addressing = content_rows
        .iter()
        .find(|row| row.contains("Addressing"))
        .expect("addressing row");
    let mtu = content_rows
        .iter()
        .find(|row| row.contains("MTU") && row.contains("1500"))
        .expect("mtu row");
    assert_eq!(
        char_col(addressing, "▣"),
        char_col(mtu, "1500"),
        "radio and input controls align: addressing={addressing:?} mtu={mtu:?}"
    );

    let addressing_y = content_rows
        .iter()
        .position(|row| row.contains("Addressing"))
        .expect("addressing y");
    let mtu_y = content_rows
        .iter()
        .position(|row| row.contains("MTU"))
        .expect("mtu y");
    let details_y = content_rows
        .iter()
        .position(|row| row.contains("Details") && row.contains('/'))
        .expect("details y");
    let apply_y = content_rows
        .iter()
        .position(|row| row.contains("Apply network"))
        .expect("apply y");
    assert!(
        content_rows[details_y - 1].trim().is_empty(),
        "blank line before Details form title"
    );
    assert_eq!(
        mtu_y,
        addressing_y + 1,
        "one-line form controls sit together without an empty row"
    );
    assert_eq!(
        details_y,
        mtu_y + 2,
        "exactly one blank row before the next section block"
    );
    assert!(content_rows[mtu_y + 1].trim().is_empty());
    assert_eq!(
        apply_y,
        content_rows.len() - 2,
        "apply action sits above the blank bottom line"
    );
    assert!(
        content_rows[apply_y + 1].trim().is_empty(),
        "one empty line below the button row"
    );
    assert!(
        content_rows[..apply_y]
            .iter()
            .all(|row| !row.contains("Apply network")),
        "apply action is not inline in the form body"
    );
    let first_used = content_rows
        .iter()
        .position(|row| !row.trim().is_empty())
        .expect("used content");
    let last_form = content_rows[..apply_y]
        .iter()
        .rposition(|row| !row.trim().is_empty())
        .expect("form content");
    for pair in content_rows[first_used..=last_form].windows(2) {
        assert!(
            !(pair[0].trim().is_empty() && pair[1].trim().is_empty()),
            "more than one blank row inside form content:\n{content_text}"
        );
    }
    // Action button is left-aligned with the title column and has Discard beside it.
    let action_row = 1 + apply_y as u16;
    let theme = *app.theme();
    assert!(content_rows[apply_y].contains("Discard"));
    assert_eq!(
        buf.cell((content_x as u16, action_row))
            .expect("action left edge")
            .bg,
        theme.divider
    );
    assert_eq!(
        buf.cell((width - 1, action_row)).expect("right side").bg,
        theme.surface,
        "buttons are no longer pinned to the right edge"
    );
}

#[test]
fn page_dialog_is_centered_on_the_screen_with_overlay_surface_and_pink_border() {
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        vec![query_capability(
            "fixture.status",
            json!({"type": "object", "properties": {}}),
        )],
        json!({}),
        |_draft, _page| {
            let content = ViewNode {
                id: "dialog_content".to_owned(),
                kind: ViewNodeKind::ReadOnly,
                label: Some("Content".to_owned()),
                title: None,
                help: None,
                value: Some(json!("inside popup")),
                children: Vec::new(),
                action: None,
                fallback: None,
                required: None,
                accessibility: None,
                extensions: BTreeMap::new(),
            };
            let mut dialog = ViewNode {
                id: "edit_dialog".to_owned(),
                kind: ViewNodeKind::Dialogs,
                label: None,
                title: Some("Edit".to_owned()),
                help: None,
                value: None,
                children: vec![content],
                action: None,
                fallback: None,
                required: None,
                accessibility: None,
                extensions: BTreeMap::new(),
            };
            dialog.title = Some("Edit".to_owned());
            View {
                title: Some("Main".to_owned()),
                nodes: vec![dialog],
            }
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("render-dialog-center");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    let width = 100;
    let height = 30;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let top = rows
        .iter()
        .position(|row| row.contains('╭') && row.contains('╮'))
        .expect("dialog top border");
    let chars: Vec<char> = rows[top].chars().collect();
    let left = chars.iter().position(|c| *c == '╭').expect("left corner");
    let right = chars.iter().rposition(|c| *c == '╮').expect("right corner");
    assert_eq!(
        left + right,
        usize::from(width) - 1,
        "dialog must be centered across the whole screen, not the content pane"
    );
    let content_x = usize::from((width / 4).clamp(26, 34) + 2);
    assert!(left < content_x, "popup extends over the sidebar");
    let theme = *app.theme();
    assert_eq!(
        buf.cell((left as u16, top as u16)).expect("border").fg,
        theme.popup_border
    );
    let interior = buf
        .cell(((left + 2) as u16, (top + 1) as u16))
        .expect("dialog interior");
    assert_eq!(interior.bg, theme.overlay_surface());
    assert_ne!(interior.bg, theme.surface);
}

#[test]
fn plain_fields_pack_together_and_hints_get_one_trailing_blank_row() {
    let schema = json!({
        "type": "object",
        "properties": {
            "one": {"type": "string"},
            "two": {"type": "string"},
            "three": {"type": "string"},
            "four": {"type": "string"}
        }
    });
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        vec![mutation_capability(
            "fixture.set",
            schema,
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        )],
        json!({"one": "a", "two": "b", "three": "c", "four": "d"}),
        |draft, _page| {
            let field = |id: &str, label: &str, help: Option<&str>| ViewNode {
                id: id.to_owned(),
                kind: ViewNodeKind::Text,
                label: Some(label.to_owned()),
                title: None,
                help: help.map(str::to_owned),
                value: Some(draft.get(id).cloned().unwrap_or(json!(""))),
                children: Vec::new(),
                action: None,
                fallback: None,
                required: None,
                accessibility: None,
                extensions: BTreeMap::from([(
                    crate::view::BINDING_EXTENSION.to_owned(),
                    json!({"capability": "fixture.set", "argument": id}),
                )]),
            };
            View {
                title: Some("Main".to_owned()),
                nodes: vec![
                    field("one", "One", None),
                    field("two", "Two", None),
                    field("three", "Three", Some("Third field hint")),
                    field("four", "Four", None),
                ],
            }
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("render-compact-fields");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    let width = 100;
    let height = 24;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let content_x = (width / 4).clamp(26, 34) + 2;
    let content_rows: Vec<String> = rows
        .iter()
        .map(|row| row.chars().skip(content_x as usize).collect())
        .collect();
    let y = |label: &str| {
        content_rows
            .iter()
            .position(|row| row.contains(label))
            .unwrap_or_else(|| panic!("missing {label} in:\n{}", content_rows.join("\n")))
    };
    let one = y("One");
    let two = y("Two");
    let three = y("Three");
    let four = y("Four");
    assert_eq!(two, one + 1, "plain fields are adjacent");
    assert_eq!(three, two + 1, "plain fields are adjacent");
    assert!(
        content_rows[three + 1].contains("Third field hint"),
        "hint sits directly below its field"
    );
    assert!(
        content_rows[three + 2].trim().is_empty(),
        "one blank row follows a hint"
    );
    assert_eq!(four, three + 3, "next field follows hint and blank row");
}

#[test]
fn help_popup_uses_crush_dialog_frame_and_grouped_help() {
    let (mut app, _root, _theme) = appearance_app();
    app.handle_key(key(KeyCode::Char('?')));
    assert!(matches!(app.overlay(), Some(crate::app::Overlay::Help)));
    let width = 100;
    let height = 32;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let text = rows.join("\n");
    for needle in [
        "╭",
        "╮",
        "Help",
        "╱",
        "Navigation",
        "Application",
        "search modules and capabilities",
        "Esc/?",
        "close",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in help:\n{text}");
    }
    assert!(
        rows.iter()
            .any(|row| row.contains("Help") && row.contains('╱')),
        "dialog title has the Crush slash gradient rule:\n{text}"
    );
    let top = rows
        .iter()
        .position(|row| row.contains('╭') && row.contains('╮'))
        .expect("dialog top border");
    let chars: Vec<char> = rows[top].chars().collect();
    let left = chars.iter().position(|c| *c == '╭').expect("left corner");
    let right = chars.iter().rposition(|c| *c == '╮').expect("right corner");
    assert_eq!(
        buf.cell((left as u16, top as u16)).expect("border").fg,
        app.theme().popup_border,
        "popup border uses the pink keyword colour"
    );
    assert_eq!(
        left + right,
        usize::from(width) - 1,
        "help popup is centered across the whole screen"
    );
    let gap_row: String = rows[top + 2]
        .chars()
        .skip(left + 1)
        .take(right - left - 1)
        .collect();
    assert!(
        gap_row.trim().is_empty(),
        "dialog interior must be opaque, no background bleed: {gap_row:?}"
    );
    assert_eq!(
        buf.cell(((left + 2) as u16, (top + 2) as u16))
            .expect("help interior")
            .bg,
        app.theme().overlay_surface(),
        "help popup uses the distinct overlay surface"
    );
}

#[test]
fn action_and_quit_buttons_share_the_same_button_style() {
    let (mut app, _root, _theme) = appearance_app();
    app.open_page("appearance", "themes").expect("open themes");
    let width = 100;
    let height = 28;
    let theme = *app.theme();
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let row = rows
        .iter()
        .position(|row| row.contains("Apply theme"))
        .expect("apply action");
    let x = char_col(&rows[row], "Apply theme") as u16;
    let cell = buf.cell((x, row as u16)).expect("action cell");
    assert_eq!(
        cell.bg, theme.divider,
        "unselected action uses button background"
    );
    assert!(!rows[row].contains("▸ Apply theme"), "no text caret button");

    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Tab));
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let row = rows
        .iter()
        .position(|row| row.contains("Apply theme"))
        .expect("apply action");
    let x = char_col(&rows[row], "Apply theme") as u16;
    let cell = buf.cell((x, row as u16)).expect("focused action cell");
    assert_eq!(
        cell.bg, theme.primary,
        "focused action uses selected button style"
    );
    assert!(cell.modifier.contains(Modifier::BOLD));

    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::Char('q')));
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let button_row = rows
        .iter()
        .position(|row| row.contains("Yes") && row.contains("No"))
        .expect("quit buttons");
    let no_x = char_col(&rows[button_row], "No") as u16;
    let no = buf.cell((no_x, button_row as u16)).expect("quit no");
    assert_eq!(
        no.bg,
        Color::Indexed(205),
        "selected quit button uses rtop's pink button fill"
    );
    assert!(no.modifier.contains(Modifier::UNDERLINED));
    assert!(
        !no.modifier.contains(Modifier::BOLD),
        "rtop quit selection underlines rather than bolding"
    );
}

#[test]
fn quit_dialog_uses_colorful_marmalade_border_buttons_and_blank_rows() {
    let (mut app, _root, _theme) = appearance_app();
    app.handle_key(key(KeyCode::Char('q')));
    assert!(matches!(
        app.overlay(),
        Some(crate::app::Overlay::Quit {
            selected: crate::app::QuitChoice::No,
            dirty_pages: 0
        })
    ));
    let width = 100;
    let height = 30;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let text = rows.join("\n");
    for needle in [
        "Are you sure you want to quit?",
        "Yes",
        "No",
        "╭",
        "╮",
        "╰",
        "╯",
    ] {
        assert!(
            text.contains(needle),
            "missing `{needle}` in quit dialog:\n{text}"
        );
    }
    assert!(
        !text.contains("Quitting will discard all unapplied changes."),
        "clean quit has no discard warning:\n{text}"
    );
    assert!(
        !text.contains("Apply"),
        "clean quit keeps Yes/No only:\n{text}"
    );
    let top = rows
        .iter()
        .position(|row| row.contains('╭') && row.contains('╮'))
        .expect("quit top border");
    let chars: Vec<char> = rows[top].chars().collect();
    let left = chars.iter().position(|c| *c == '╭').expect("left corner");
    let right = chars.iter().rposition(|c| *c == '╮').expect("right corner");
    let interior =
        |row: &str| -> String { row.chars().skip(left + 1).take(right - left - 1).collect() };
    assert!(interior(&rows[top + 1]).trim().is_empty(), "empty top line");
    assert!(rows[top + 2].contains("Are you sure you want to quit?"));
    assert!(
        interior(&rows[top + 3]).trim().is_empty(),
        "empty line before buttons"
    );
    assert!(rows[top + 4].contains("Yes") && rows[top + 4].contains("No"));
    assert!(
        rows[top + 5].contains('╰') && rows[top + 5].contains('╯'),
        "rtop quit modal has no extra blank row before the bottom border"
    );

    let theme = *app.theme();
    let interior_cell = buf
        .cell(((left + 2) as u16, (top + 1) as u16))
        .expect("quit interior");
    assert_eq!(
        interior_cell.bg,
        Color::Indexed(234),
        "rtop quit modal background"
    );
    assert_ne!(interior_cell.bg, theme.surface);

    let border_colors: Vec<Color> = (0..width)
        .filter_map(|x| buf.cell((x, top as u16)))
        .filter(|cell| cell.symbol() == "─")
        .map(|cell| cell.fg)
        .collect();
    assert!(
        border_colors.windows(2).any(|pair| pair[0] != pair[1]),
        "border must have a colorful gradient: {border_colors:?}"
    );
    let modal_width = right - left + 1;
    let modal_height = 6;
    let perimeter = 2 * (modal_width + modal_height) - 4;
    assert_eq!(
        border_colors.first().copied(),
        Some(sample_gradient(
            &theme.quit_frame,
            1.0 / (perimeter - 1) as f32
        )),
        "rtop quit frame uses its perimeter gradient starting from pink"
    );
    let message_colors: Vec<Color> = ((left + 1)..right)
        .filter_map(|x| buf.cell((x as u16, (top + 2) as u16)))
        .filter(|cell| !cell.symbol().trim().is_empty())
        .map(|cell| cell.fg)
        .collect();
    assert!(
        message_colors.windows(2).any(|pair| pair[0] != pair[1]),
        "quit message uses rtop's colour gradient: {message_colors:?}"
    );

    let yes_x = char_col(&rows[top + 4], "Yes") as u16;
    let no_x = char_col(&rows[top + 4], "No") as u16;
    let yes = buf.cell((yes_x, (top + 4) as u16)).expect("yes");
    let no = buf.cell((no_x, (top + 4) as u16)).expect("no");
    assert_eq!(yes.bg, Color::Indexed(246));
    assert_eq!(no.bg, Color::Indexed(205));
    assert_eq!(yes.fg, Color::Indexed(231));
    assert_eq!(no.fg, Color::Indexed(231));
    assert!(no.modifier.contains(Modifier::UNDERLINED));
}

#[test]
fn dirty_quit_dialog_shows_warning_three_buttons_and_default_no() {
    let (mut app, _root, _theme) = appearance_app();
    app.open_page("appearance", "themes").expect("themes");
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Right));
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::Char('q')));
    assert!(matches!(
        app.overlay(),
        Some(crate::app::Overlay::Quit {
            selected: crate::app::QuitChoice::No,
            dirty_pages: 1
        })
    ));
    let width = 100;
    let height = 30;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let text = rows.join("\n");
    for needle in [
        "Are you sure you want to quit?",
        "! Quitting will discard all unapplied changes.",
        "Yes",
        "No",
        "Apply",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    let top = rows
        .iter()
        .position(|row| row.contains('╭') && row.contains('╮'))
        .expect("quit top border");
    assert!(rows[top + 2].contains("Are you sure you want to quit?"));
    assert!(rows[top + 3].contains("! Quitting will discard all unapplied changes."));
    assert!(
        rows[top + 5].contains("Yes")
            && rows[top + 5].contains("No")
            && rows[top + 5].contains("Apply")
    );
    let yes_x = char_col(&rows[top + 5], "Yes") as u16;
    let no_x = char_col(&rows[top + 5], "No") as u16;
    let apply_x = char_col(&rows[top + 5], "Apply") as u16;
    let yes = buf.cell((yes_x, (top + 5) as u16)).expect("yes");
    let no = buf.cell((no_x, (top + 5) as u16)).expect("no");
    let apply = buf.cell((apply_x, (top + 5) as u16)).expect("apply");
    assert_eq!(no.bg, Color::Indexed(205), "No is selected by default");
    assert_ne!(yes.bg, Color::Indexed(205));
    assert_ne!(apply.bg, Color::Indexed(205));
    assert_eq!(yes.bg, Color::Indexed(246));
    assert_eq!(apply.bg, Color::Indexed(246));

    // Right from No selects Apply.
    app.handle_key(key(KeyCode::Right));
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let top = rows
        .iter()
        .position(|row| row.contains('╭') && row.contains('╮'))
        .expect("quit top border");
    let apply_x = char_col(&rows[top + 5], "Apply") as u16;
    let apply = buf
        .cell((apply_x, (top + 5) as u16))
        .expect("selected apply");
    assert_eq!(apply.bg, Color::Indexed(205));
    assert!(apply.modifier.contains(Modifier::UNDERLINED));
}

#[test]
fn preview_panel_title_is_muted_dashed_and_matches_hint_colour() {
    let (mut app, _root, _theme) = demo_app();
    let cursor = app
        .navigation()
        .rows()
        .iter()
        .position(|row| row.label == "Interfaces")
        .expect("interfaces row");
    app.nav_cursor = cursor;
    let width = 100;
    let height = 28;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let content_x = ((width / 4).clamp(26, 34) + 2) as usize;
    let content_row = |row: &str| -> String { row.chars().skip(content_x).collect() };
    let title_row = rows
        .iter()
        .position(|row| {
            content_row(row).contains("Network > Interfaces") && content_row(row).contains('/')
        })
        .expect("preview title");
    assert!(
        content_row(&rows[title_row - 1]).trim().is_empty(),
        "blank line before preview title"
    );
    assert!(
        content_row(&rows[title_row + 1]).trim().is_empty(),
        "blank line after preview title"
    );
    let theme = *app.theme();
    let title_x = char_col(&rows[title_row], "Network") as u16;
    let title_cell = buf
        .cell((title_x, title_row as u16))
        .expect("preview title cell");
    assert_eq!(title_cell.fg, theme.muted, "preview title is muted grey");
    assert!(!title_cell.modifier.contains(Modifier::BOLD));
    let slash_colors: Vec<Color> = (0..width)
        .filter_map(|x| buf.cell((x, title_row as u16)))
        .filter(|cell| cell.symbol() == "/")
        .map(|cell| cell.fg)
        .collect();
    assert!(slash_colors.len() > 8, "preview title dashes missing");
    assert!(
        slash_colors.iter().all(|color| *color == theme.muted),
        "preview dashes use hint colour: {slash_colors:?}"
    );
    let footer_row = height as usize - 1;
    let footer = &rows[footer_row];
    assert!(footer.contains("↑↓ navigate"), "footer hints: {footer}");
    let hint_x = char_col(footer, "navigate") as u16;
    let hint_cell = buf
        .cell((hint_x, footer_row as u16))
        .expect("footer hint cell");
    assert_eq!(hint_cell.fg, theme.muted);
    assert_eq!(
        slash_colors[0], hint_cell.fg,
        "preview dashes match footer hint colour"
    );
    assert!(
        !rows[..footer_row]
            .iter()
            .any(|row| row.contains("Enter open")),
        "no duplicate in-pane navigation hints"
    );
}

#[test]
fn bottom_bar_is_single_row_and_uses_compact_navigation_hints() {
    let (mut app, _root, _theme) = demo_app();
    let width = 100;
    let height = 24;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    assert!(
        !rows.iter().any(|row| row.contains("Enter open")),
        "category selection must not advertise Enter activation: {rows:#?}"
    );
    let footer = rows.last().expect("footer row");
    assert!(footer.contains("↑↓ navigate"), "browser footer: {footer}");
    assert!(
        !footer.contains("move up") && !footer.contains("move down"),
        "{footer}"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("page closed") || row.contains("draft discarded")),
        "no status row content"
    );

    app.handle_key(key(KeyCode::Down));
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let hint_rows: Vec<&String> = rows
        .iter()
        .filter(|row| row.contains("Enter open"))
        .collect();
    assert_eq!(hint_rows.len(), 1, "one hint row, got: {hint_rows:?}");
    let footer = rows.last().expect("footer row");
    assert!(footer.contains("Enter open"), "page footer: {footer}");

    // Transaction and operation overlays share the compact navigation hint.
    app.handle_key(key(KeyCode::Char('t')));
    let buf = render_buffer(&mut app, width, height);
    let footer = buffer_rows(&buf, Rect::new(0, 0, width, height))
        .pop()
        .expect("footer");
    assert!(
        footer.contains("↑↓ navigate"),
        "transactions footer: {footer}"
    );
    assert!(!footer.contains("move up") && !footer.contains("move down"));
    app.handle_key(key(KeyCode::Esc));

    app.handle_key(key(KeyCode::Char('o')));
    let buf = render_buffer(&mut app, width, height);
    let footer = buffer_rows(&buf, Rect::new(0, 0, width, height))
        .pop()
        .expect("footer");
    assert!(
        footer.contains("↑↓ navigate"),
        "operations footer: {footer}"
    );
    assert!(!footer.contains("move up") && !footer.contains("move down"));
    app.handle_key(key(KeyCode::Esc));

    // Capabilities picker on a page uses the same compact hint.
    app.open_page("appearance", "themes").expect("open themes");
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Char('f')));
    let buf = render_buffer(&mut app, width, height);
    let footer = buffer_rows(&buf, Rect::new(0, 0, width, height))
        .pop()
        .expect("footer");
    assert!(
        footer.contains("↑↓ navigate"),
        "capabilities footer: {footer}"
    );
    assert!(!footer.contains("move up") && !footer.contains("move down"));
    app.handle_key(key(KeyCode::Esc));

    // Full help keeps the same compact wording without move up/down.
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::Char('?')));
    let buf = render_buffer(&mut app, width, 32);
    let text = buffer_text(&buf, Rect::new(0, 0, width, 32));
    assert!(text.contains("↑↓"), "{text}");
    assert!(text.contains("navigate"), "{text}");
    assert!(
        !text.contains("move up") && !text.contains("move down"),
        "{text}"
    );
}

#[test]
fn preview_content_uses_the_recovered_bottom_row() {
    let (mut plane, caller, _root, _theme) = control_plane("render-dense-preview");
    let pages: Vec<(String, String, i32)> = (1..=30)
        .map(|index| (format!("p{index}"), format!("Dense Page {index}"), index))
        .collect();
    let page_refs: Vec<(&str, &str, i32)> = pages
        .iter()
        .map(|(id, title, order)| (id.as_str(), title.as_str(), *order))
        .collect();
    let fixture = FixtureModule::new(
        "dense",
        "storage",
        "Storage",
        "Dense",
        0,
        &page_refs,
        Vec::new(),
        json!({}),
        |_draft, _page| View {
            title: Some("Dense".to_owned()),
            nodes: Vec::new(),
        },
    );
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    let cursor = app
        .navigation()
        .rows()
        .iter()
        .position(|row| row.label == "Storage")
        .expect("storage category row");
    app.nav_cursor = cursor;
    let width = 100;
    let height = 20;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    assert!(
        rows[height as usize - 2].contains("Dense Page"),
        "preview list fills the row above the footer: {rows:#?}"
    );
    assert!(
        !rows[height as usize - 2].contains("Enter open"),
        "preview pane has no duplicate hint line"
    );
    assert!(rows[height as usize - 1].contains("↑↓ navigate"));
}

#[test]
fn navigation_rendering_uses_explicit_page_scroll_and_wraps() {
    let (mut plane, caller, _root, _theme) = control_plane("render-dense-nav-scroll");
    let pages: Vec<(String, String, i32)> = (1..=50)
        .map(|index| (format!("p{index}"), format!("Page {index:02}"), index))
        .collect();
    let page_refs: Vec<(&str, &str, i32)> = pages
        .iter()
        .map(|(id, title, order)| (id.as_str(), title.as_str(), *order))
        .collect();
    let fixture = FixtureModule::new(
        "dense",
        "storage",
        "Storage",
        "Dense",
        0,
        &page_refs,
        Vec::new(),
        json!({}),
        |_draft, _page| View {
            title: Some("Dense".to_owned()),
            nodes: Vec::new(),
        },
    );
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    let width = 100;
    let height = 20;
    let nav_width = (width / 4).clamp(26, 34) as usize;
    let sidebar = |app: &mut App| {
        let buf = render_buffer(app, width, height);
        buffer_rows(&buf, Rect::new(0, 0, width, height))
            .into_iter()
            .skip(3)
            .take(16)
            .map(|row| row.chars().take(nav_width).collect::<String>())
            .collect::<Vec<_>>()
    };

    let top = sidebar(&mut app);
    assert_eq!(app.nav_viewport_height, 16);
    assert!(
        top[0].contains("Appearance"),
        "top starts at the first alphabetical category: {top:#?}"
    );
    app.handle_key(key(KeyCode::PageDown));
    assert_eq!((app.nav_cursor, app.nav_scroll), (16, 16));
    let next = sidebar(&mut app);
    assert!(
        next[0].contains("Page 14") && !next.join("\n").contains("Page 13"),
        "PageDown jumps the rendered tree by a full viewport: {next:#?}"
    );

    app.handle_key(key(KeyCode::PageUp));
    assert_eq!((app.nav_cursor, app.nav_scroll), (0, 0));
    app.handle_key(key(KeyCode::Up));
    let rows = app.navigation().rows().len();
    assert_eq!(app.nav_cursor, rows - 1);
    assert_eq!(app.nav_scroll, rows - 16);
    let bottom = sidebar(&mut app);
    assert!(
        bottom.iter().any(|row| row.contains("Page 50")),
        "Up at top renders the last row: {bottom:#?}"
    );
    app.handle_key(key(KeyCode::Down));
    assert_eq!((app.nav_cursor, app.nav_scroll), (0, 0));
    let top_again = sidebar(&mut app);
    assert!(
        top_again[0].contains("Appearance"),
        "Down at bottom returns to the first row: {top_again:#?}"
    );
    let buf = render_buffer(&mut app, width, height);
    let footer = buffer_rows(&buf, Rect::new(0, 0, width, height))
        .pop()
        .expect("footer");
    assert!(
        footer.contains("PgUp/PgDn"),
        "footer advertises page scrolling: {footer}"
    );
}

#[test]
fn error_dialog_uses_crush_frame_and_shows_code_and_message() {
    let (mut app, _root, _theme) = appearance_app();
    let _ = app.open_page("missing", "page").expect_err("missing page");
    let width = 100;
    let height = 26;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let text = rows.join("\n");
    for needle in [
        "Error",
        "EUNAVAILABLE",
        "missing/page",
        "not available",
        "╭",
        "╮",
        "╱",
        "Enter/Esc",
        "close",
    ] {
        assert!(
            text.contains(needle),
            "missing `{needle}` in error dialog:\n{text}"
        );
    }
    assert!(
        rows.iter()
            .any(|row| row.contains("Error") && row.contains('╱')),
        "error dialog has Crush slash title rule:\n{text}"
    );
    assert!(rows.last().expect("footer").contains("Enter/Esc close"));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.overlay().is_none(), "Esc closes error dialog");
}

#[test]
fn shared_page_margins_cover_browser_forms_and_tables() {
    let (mut app, _root, _theme) = demo_app();
    for page in [
        None,
        Some(("system", "general")),
        Some(("system", "advanced")),
        Some(("storage", "filesystems")),
    ] {
        if let Some((class, id)) = page {
            app.open_page(class, id).unwrap();
        }
        for width in [80, 102, 132] {
            let buf = render_buffer(&mut app, width, 36);
            let left = (width / 4).clamp(26, 34) + 3;
            let right = width - 4;
            assert!(
                (left..=right).all(|x| buf[(x, 1)].symbol() == " "),
                "{page:?}"
            );
            assert_ne!(buf[(left, 2)].symbol(), " ", "{page:?}");
            assert_eq!(buf[(right, 2)].symbol(), "/", "{page:?}");
            for y in 1..35 {
                for x in [left - 1, left - 2, right + 1, right + 2, right + 3] {
                    if x == left - 2 && matches!(buf[(x, y)].symbol(), "▸" | ">") {
                        continue;
                    }
                    if x == right + 2 && matches!(buf[(x, y)].symbol(), "┃" | "│" | "#" | "|") {
                        continue;
                    }
                    assert_eq!(buf[(x, y)].symbol(), " ", "{page:?} {width} {x},{y}");
                }
            }
        }
    }
}

#[test]
fn browser_screen_renders_navigation_tree_and_detail() {
    let (mut app, _root, _theme) = appearance_app();
    assert!(matches!(app.screen(), crate::app::Screen::Browser));
    let width = 96;
    let height = 24;
    let buf = render_buffer(&mut app, width, height);
    let text = buffer_text(&buf, Rect::new(0, 0, width, height));
    assert!(text.contains("Raven Setup"), "{text}");
    assert!(text.contains("Appearance"), "{text}");
    assert!(text.contains("Themes"), "{text}");
    assert!(text.contains("/") || text.contains("search"), "{text}");
}

#[test]
fn category_preview_renders_markdown_and_enter_keeps_browser_view() {
    let (mut app, _root, _theme) = demo_app();
    app.nav_cursor = app
        .navigation()
        .rows()
        .iter()
        .position(|row| row.label == "System")
        .expect("System category");
    let width = 100;
    let height = 28;
    let before = render_buffer(&mut app, width, height);
    let before_rows = buffer_rows(&before, Rect::new(0, 0, width, height));
    let text = before_rows.join("\n");
    for needle in [
        "System",
        "Host identity, date and time, locale, services and logging.",
        "Configure the machine's name",
        "running daemons and diagnostic",
        "General",
        "Advanced",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    assert!(
        !text.contains("**"),
        "markdown markers are rendered, not printed:\n{text}"
    );

    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.screen(), crate::app::Screen::Browser));
    let after = render_buffer(&mut app, width, height);
    let after_rows = buffer_rows(&after, Rect::new(0, 0, width, height));
    assert_eq!(
        before_rows, after_rows,
        "Enter on a category must leave the browser preview unchanged"
    );
}

#[test]
fn progress_node_and_operation_progress_render_glamour_bars() {
    let schema = json!({"type": "object", "properties": {}});
    let view = |_draft: &serde_json::Value, page: &str| {
        let mut node = ViewNode {
            id: "job_progress".to_owned(),
            kind: ViewNodeKind::Progress,
            label: Some("Job".to_owned()),
            title: None,
            help: None,
            value: Some(json!({"done": 4, "total": 10, "message": "Installing"})),
            children: Vec::new(),
            action: None,
            fallback: None,
            required: None,
            accessibility: None,
            extensions: BTreeMap::new(),
        };
        if page != "progress" {
            node.kind = ViewNodeKind::Text;
            node.value = Some(json!("main"));
        }
        View {
            title: Some("Progress".to_owned()),
            nodes: vec![node],
        }
    };
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("progress", "Progress", 10)],
        vec![
            query_capability("fixture.status", schema.clone()),
            mutation_capability(
                "fixture.set",
                schema,
                false,
                raven_setup::transaction::TransactionSemantics::Compensating,
            ),
        ],
        json!({}),
        view,
    );
    let (mut plane, caller, _root, _theme) = control_plane("render-progress");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "progress").expect("open progress");
    let caller_ref = app.caller().clone();
    let op = app
        .plane_mut()
        .start_operation(
            &caller_ref,
            "install",
            "fixture",
            vec!["running".to_owned()],
        )
        .expect("start op");
    app.plane_mut()
        .update_operation(&op.id, "running", 3, 10, "items", Some("copying"))
        .expect("update op");
    let buf = render_buffer(&mut app, 100, 26);
    let text = buffer_text(&buf, Rect::new(0, 0, 100, 26));
    assert!(text.contains("40%"), "view progress bar: {text}");
    assert!(text.contains("Installing"), "{text}");
    app.handle_key(key(KeyCode::Char('o')));
    // The operations overlay replaces the page; pressing o again from the page is still valid.
    let buf = render_buffer(&mut app, 100, 26);
    let text = buffer_text(&buf, Rect::new(0, 0, 100, 26));
    assert!(
        text.contains("Operations") || text.contains("fixture"),
        "{text}"
    );
}

#[test]
fn plan_overlay_renders_diff_and_confirm_cancel_controls() {
    let (mut app, _root, _theme) = appearance_app();
    app.open_page("appearance", "themes").expect("open page");
    // Focus choice, move to mono and commit, then preview plan.
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Right));
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Char('p')));
    let width = 100;
    let height = 30;
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    draw(Rect::new(0, 0, width, height), &mut buf, &mut app);
    let text = buffer_text(&buf, Rect::new(0, 0, width, height));
    for needle in ["Plan", "compensating", "apply", "cancel"] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
}

#[test]
fn footer_help_line_clears_any_stale_tail_before_a_shorter_keymap() {
    let (mut app, _root, _theme) = demo_app();
    let width = 100u16;
    let height = 24u16;
    let footer = Rect::new(0, height - 1, width, 1);
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    for x in 0..width {
        buf.cell_mut((x, height - 1))
            .expect("footer cell")
            .set_symbol("X");
    }
    render_help_keymap(&mut buf, footer, &app);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    assert!(rows[height as usize - 1].contains("↑↓ navigate"));
    assert!(!rows[height as usize - 1].contains('X'));

    app.handle_key(key(KeyCode::Char('?')));
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    for x in 0..width {
        buf.cell_mut((x, height - 1))
            .expect("footer cell")
            .set_symbol("X");
    }
    render_help_keymap(&mut buf, footer, &app);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    let row = &rows[height as usize - 1];
    assert!(row.contains("Esc close"), "help footer: {row}");
    assert!(!row.contains("navigate"), "stale navigation footer: {row}");
    assert!(!row.contains('X'), "stale footer tail: {row}");
}

#[test]
fn footer_replays_through_native_terminus_and_redraws_without_stale_cells() {
    use crossterm::{execute, terminal};
    use ratatui::{TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect as TuiRect};
    use raven_fb::{PixelFormat, ScreenBuffer, TextConsole, present::ConsoleLayout};

    let (mut app, _root, _theme) = demo_app();
    let (cols, rows) = (106u16, 30u16);
    let layout = ConsoleLayout::new(1280, 720).expect("native 720p layout");
    assert_eq!(
        (layout.columns(), layout.rows()),
        (u32::from(cols), u32::from(rows))
    );
    for symbol in [
        '↑', '↓', '•', '…', '⚙', '─', '│', '┃', '├', '╭', '╮', '╰', '╯', '╱', '◆', '▸', '▾', '☐',
        '☑', '▣',
    ] {
        assert!(
            layout.font.has_glyph(symbol),
            "footer symbol U+{:04X} unsupported",
            symbol as u32
        );
    }

    let area = TuiRect::new(0, 0, cols, rows);
    let make_terminal = || {
        let mut backend = CrosstermBackend::new(Vec::new());
        execute!(
            backend,
            terminal::EnterAlternateScreen,
            crossterm::cursor::Hide
        )
        .expect("terminal setup");
        ratatui::Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Fixed(area),
            },
        )
        .expect("terminal")
    };
    let draw_frame =
        |terminal: &mut ratatui::Terminal<CrosstermBackend<Vec<u8>>>, app: &mut App| -> Vec<u8> {
            let start = terminal.backend().writer().len();
            execute!(terminal.backend_mut(), terminal::BeginSynchronizedUpdate).unwrap();
            terminal
                .draw(|frame| draw(frame.area(), frame.buffer_mut(), app))
                .unwrap();
            execute!(terminal.backend_mut(), terminal::EndSynchronizedUpdate).unwrap();
            terminal.backend().writer()[start..].to_vec()
        };
    let replay_full = |commands: &[u8]| -> Vec<u8> {
        let mut pixels = vec![0u8; (layout.width * layout.height * 4) as usize];
        let mut screen = ScreenBuffer {
            pixels: &mut pixels,
            width: layout.width,
            height: layout.height,
            pitch: layout.width * 4,
            format: PixelFormat::Rgb888,
        };
        let mut console = TextConsole::with_font(&screen, layout.font).unwrap();
        console.clear(&mut screen).unwrap();
        for chunk in commands.chunks(5) {
            console.write(&mut screen, chunk).unwrap();
        }
        pixels
    };

    let mut terminal = make_terminal();
    let first_commands = draw_frame(&mut terminal, &mut app);
    let mut incremental_pixels = vec![0u8; (layout.width * layout.height * 4) as usize];
    let mut console = {
        let screen = ScreenBuffer {
            pixels: &mut incremental_pixels,
            width: layout.width,
            height: layout.height,
            pitch: layout.width * 4,
            format: PixelFormat::Rgb888,
        };
        TextConsole::with_font(&screen, layout.font).unwrap()
    };
    {
        let mut screen = ScreenBuffer {
            pixels: &mut incremental_pixels,
            width: layout.width,
            height: layout.height,
            pitch: layout.width * 4,
            format: PixelFormat::Rgb888,
        };
        console.clear(&mut screen).unwrap();
        for chunk in first_commands.chunks(5) {
            console.write(&mut screen, chunk).unwrap();
        }
    }
    let first_buffer = render_buffer(&mut app, cols, rows);
    let footer_row = rows as usize - 1;
    let first_rows = buffer_rows(&first_buffer, area);
    let footer = &first_rows[footer_row];
    assert!(footer.contains("↑↓ navigate"), "footer: {footer}");
    assert!(footer.contains("•"), "separator missing: {footer}");
    for symbol in footer.chars() {
        if symbol != ' ' && symbol != '?' {
            assert!(
                layout.font.has_glyph(symbol),
                "footer character U+{:04X} unsupported: {footer}",
                symbol as u32
            );
        }
    }

    // Switch to the short Help overlay footer and apply only Ratatui's incremental diff.
    app.handle_key(key(KeyCode::Char('?')));
    let second_commands = draw_frame(&mut terminal, &mut app);
    {
        let mut screen = ScreenBuffer {
            pixels: &mut incremental_pixels,
            width: layout.width,
            height: layout.height,
            pitch: layout.width * 4,
            format: PixelFormat::Rgb888,
        };
        for chunk in second_commands.chunks(3) {
            console.write(&mut screen, chunk).unwrap();
        }
    }
    let incremental = incremental_pixels.clone();

    // A fresh full-frame renderer output must match the incremental result pixel-for-pixel.
    let fresh_commands = draw_frame(&mut make_terminal(), &mut app);
    let fresh_pixels = replay_full(&fresh_commands);
    assert_eq!(
        incremental, fresh_pixels,
        "incremental footer redraw left stale pixels"
    );
    let second_buffer = render_buffer(&mut app, cols, rows);
    let second_rows = buffer_rows(&second_buffer, area);
    assert!(
        second_rows[footer_row].contains("Esc close"),
        "help footer: {}",
        second_rows[footer_row]
    );
    assert!(
        !second_rows[footer_row].contains("navigate"),
        "stale navigation footer: {}",
        second_rows[footer_row]
    );
}
