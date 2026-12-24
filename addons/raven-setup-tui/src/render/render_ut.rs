// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use raven_setup::session::{View, ViewNode, ViewNodeKind};
use serde_json::json;

use super::{draw, render_buffer};
use crate::app::App;
use crate::test_support::{
    FixtureModule, buffer_rows, buffer_text, control_plane, key, mutation_capability,
    query_capability,
};
use crate::theme::DashboardTheme;
use crate::view::ClientCapabilities;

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
    assert!(rows[0].contains('\u{e0b2}'), "title start cap: {}", rows[0]);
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
        "Appearance > Themes",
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
    assert!(rows[0].contains('<'), "ascii start cap: {}", rows[0]);
    assert!(rows[0].contains('>'), "ascii segment cap: {}", rows[0]);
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
    let body_bottom = height - 2;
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
    // First tree row is the selected `System` category: `├─ System`.
    let branch = buf.cell((1, 3)).expect("branch cell");
    let label = buf.cell((4, 3)).expect("label cell");
    assert_eq!(branch.symbol(), "├");
    assert_eq!(branch.bg, sidebar_bg, "branch keeps sidebar background");
    assert_eq!(label.symbol(), "S");
    assert_eq!(label.bg, theme.selected, "only the label is selected");
}

#[test]
fn title_breadcrumb_shows_category_page_and_active_section() {
    let (mut app, _root, _theme) = demo_app();
    app.open_page("system", "advanced").expect("open advanced");
    let buf = render_buffer(&mut app, 100, 26);
    let title = buffer_rows(&buf, Rect::new(0, 0, 100, 1))
        .into_iter()
        .next()
        .expect("title row");
    for needle in ["Raven Setup", "System > Advanced > Release profile"] {
        assert!(
            needle_in_row(&title, needle),
            "missing `{needle}` in title: {title}"
        );
    }
    assert!(!title.contains("System > System"), "{title}");

    app.open_page("system", "general").expect("open general");
    let buf = render_buffer(&mut app, 100, 26);
    let title = buffer_rows(&buf, Rect::new(0, 0, 100, 1))
        .into_iter()
        .next()
        .expect("title row");
    assert!(
        needle_in_row(&title, "System > General"),
        "missing category > page: {title}"
    );
    assert!(
        !needle_in_row(&title, "System > General > System"),
        "duplicate section crumb: {title}"
    );
}

fn needle_in_row(row: &str, needle: &str) -> bool {
    row.contains(needle)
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
    let content_x = (nav_width + 2) as usize;
    let content_rows: Vec<String> = rows
        .iter()
        .skip(1)
        .take(height as usize - 3)
        .map(|row| {
            let chars: String = row.chars().skip(content_x).collect();
            chars.trim_end().to_owned()
        })
        .collect();
    let content_text = content_rows.join("\n");
    assert!(
        !content_text.contains("Interfaces"),
        "page title repeated in content:\n{content_text}"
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
        char_col(addressing, "⦿"),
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
    let apply_y = content_rows
        .iter()
        .position(|row| row.contains("Apply network"))
        .expect("apply y");
    let details_y = content_rows
        .iter()
        .position(|row| row == "Details")
        .expect("details y");
    for (upper, lower) in [
        (addressing_y, mtu_y),
        (mtu_y, apply_y),
        (apply_y, details_y),
    ] {
        assert_eq!(lower, upper + 2, "exactly one blank row between blocks");
        assert!(content_rows[upper + 1].trim().is_empty());
    }
    let first_used = content_rows
        .iter()
        .position(|row| !row.trim().is_empty())
        .expect("used content");
    let last_used = content_rows
        .iter()
        .rposition(|row| !row.trim().is_empty())
        .expect("used content");
    for pair in content_rows[first_used..=last_used].windows(2) {
        assert!(
            !(pair[0].trim().is_empty() && pair[1].trim().is_empty()),
            "more than one blank row inside content:\n{content_text}"
        );
    }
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
        app.theme().primary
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
