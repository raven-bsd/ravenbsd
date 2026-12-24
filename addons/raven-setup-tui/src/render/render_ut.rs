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

#[test]
fn compact_plain_layout_uses_ascii_triangles_and_fits() {
    let (plane, caller, _root, _theme) = control_plane("render-compact");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::plain(),
    )
    .with_ascii(true);
    app.open_page("appearance", "themes").expect("open page");
    let width = 72;
    let height = 20;
    let buf = render_buffer(&mut app, width, height);
    let rows = buffer_rows(&buf, Rect::new(0, 0, width, height));
    assert!(rows[0].contains('<'), "ascii start cap: {}", rows[0]);
    assert!(rows[0].contains('>'), "ascii segment cap: {}", rows[0]);
    assert!(!rows[0].contains('\u{e0b2}'), "no unicode cap in ascii");
    let text = buffer_text(&buf, Rect::new(0, 0, width, height));
    assert!(text.contains("Themes"), "{text}");
    assert!(
        text.contains("Apply theme") || text.contains("Navigation"),
        "{text}"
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
