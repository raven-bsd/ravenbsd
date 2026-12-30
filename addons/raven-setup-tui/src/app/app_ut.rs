// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use crossterm::event::KeyCode;
use raven_setup::control::{ControlConfig, ControlPlane, ManualClock};
use raven_setup::session::{View, ViewNode, ViewNodeKind};
use raven_setup::transaction::TransactionState;
use raven_setup::wire::ErrorCode;
use serde_json::json;

use super::{App, FocusItem, Overlay, QuitChoice, Screen};
use crate::nav::NavRowKind;
use crate::test_support::{
    FixtureModule, buffer_rows, buffer_text, control_plane, ctrl, key, mutation_capability,
    query_capability,
};
use crate::theme::DashboardTheme;
use crate::view::{
    BINDING_EXTENSION, ClientCapabilities, DELETE_EXTENSION, DIALOG_CANCEL_EXTENSION,
    DROPDOWN_EXTENSION, EPHEMERAL_EXTENSION, INLINE_ACTION_EXTENSION, OPTIONS_EXTENSION,
    PICKER_EXTENSION, SELECTION_EXTENSION, TABLE_FILL_EXTENSION, TABS_EXTENSION,
};

fn press(app: &mut App, code: KeyCode) -> bool {
    app.handle_key(key(code))
}

fn press_event(app: &mut App, event: crossterm::event::KeyEvent) -> bool {
    app.handle_key(event)
}

fn node(id: &str, kind: ViewNodeKind, label: &str, value: serde_json::Value) -> ViewNode {
    ViewNode {
        id: id.to_owned(),
        kind,
        label: Some(label.to_owned()),
        title: None,
        help: None,
        value: Some(value),
        children: Vec::new(),
        action: None,
        fallback: None,
        required: None,
        accessibility: None,
        extensions: BTreeMap::new(),
    }
}

fn bound_text_node(
    id: &str,
    label: &str,
    value: &str,
    capability: &str,
    argument: &str,
) -> ViewNode {
    let mut node = node(id, ViewNodeKind::Text, label, json!(value));
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({"capability": capability, "argument": argument}),
    );
    node
}

fn simple_view(title: &str, nodes: Vec<ViewNode>) -> View {
    View {
        title: Some(title.to_owned()),
        nodes,
    }
}

fn char_col(row: &str, needle: &str) -> usize {
    let start = row.find(needle).unwrap_or(0);
    row[..start].chars().count()
}

fn page(app: &App) -> &super::PageState {
    match &app.screen {
        Screen::Page(page) => page,
        _ => panic!("expected page screen"),
    }
}

fn page_mut(app: &mut App) -> &mut super::PageState {
    match &mut app.screen {
        Screen::Page(page) => page,
        _ => panic!("expected page screen"),
    }
}

fn set_draft_revision(page: &super::PageState) -> String {
    page.view_result.draft_revision.clone()
}

fn fixture_capabilities(
    class: &str,
    confirmed: bool,
    schema: serde_json::Value,
) -> Vec<raven_setup::catalog::CapabilityDescriptor> {
    vec![
        query_capability(
            &format!("{class}.status"),
            json!({"type":"object","properties":{}}),
        ),
        mutation_capability(
            &format!("{class}.set"),
            schema,
            confirmed,
            raven_setup::transaction::TransactionSemantics::Compensating,
        ),
    ]
}

#[test]
fn descriptor_added_page_is_reachable_without_renderer_changes() {
    let schema = json!({"type":"object","properties":{"value":{"type":"string"}}});
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("general", "General", 10), ("advanced", "Advanced", 20)],
        fixture_capabilities("fixture", false, schema),
        json!({"value": "one"}),
        |draft, page| {
            let value = draft["value"].as_str().unwrap_or("one");
            simple_view(
                if page == "advanced" {
                    "Advanced"
                } else {
                    "General"
                },
                vec![bound_text_node(
                    "value",
                    "Value",
                    value,
                    "fixture.set",
                    "value",
                )],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-pages");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    let rows = app.navigation().rows();
    assert!(
        rows.iter()
            .any(|row| row.label == "Advanced" && matches!(row.kind, NavRowKind::Page { .. }))
    );
    app.open_page("fixture", "advanced").expect("advanced page");
    assert_eq!(page(&app).title, "Advanced");
    assert!(page(&app).fields.contains_key("value"));
    app.open_page("fixture", "general").expect("general page");
    assert_eq!(page(&app).title, "General");
}

#[test]
fn category_enter_is_noop_and_keeps_browser_preview() {
    let (plane, caller, _root, _theme) = control_plane("app-category-noop");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    assert!(matches!(app.screen(), Screen::Browser));
    assert_eq!(app.nav_cursor, 0, "Appearance category is selected first");
    assert!(matches!(
        &app.navigation().rows()[app.nav_cursor].kind,
        NavRowKind::Category { .. }
    ));
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.screen(), Screen::Browser));
    assert_eq!(app.nav_cursor, 0);
    assert!(app.overlay().is_none());
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.screen(), Screen::Browser));
    assert_eq!(app.nav_cursor, 0);

    // Moving down to a page leaf keeps browser preview; Enter opens it only explicitly.
    press(&mut app, KeyCode::Down);
    assert!(matches!(app.screen(), Screen::Browser));
    assert!(matches!(
        &app.navigation().rows()[app.nav_cursor].kind,
        NavRowKind::Page { .. }
    ));
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.screen(), Screen::Page(_)));
}

#[test]
fn quit_requires_explicit_yes_confirmation() {
    let (plane, caller, _root, _theme) = control_plane("app-quit");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    assert!(app.handle_key(key(KeyCode::Char('q'))));
    assert!(matches!(
        app.overlay(),
        Some(Overlay::Quit {
            selected: QuitChoice::No,
            dirty_pages: 0
        })
    ));
    assert!(app.handle_key(key(KeyCode::Char('n'))));
    assert!(app.overlay().is_none());

    assert!(app.handle_key(key(KeyCode::Char('q'))));
    assert!(app.handle_key(key(KeyCode::Left)));
    assert!(matches!(
        app.overlay(),
        Some(Overlay::Quit {
            selected: QuitChoice::Yes,
            dirty_pages: 0
        })
    ));
    assert!(!app.handle_key(key(KeyCode::Enter)));

    let (plane, caller, _root, _theme) = control_plane("app-quit-yes");
    let mut direct = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    assert!(direct.handle_key(key(KeyCode::Char('q'))));
    assert!(!direct.handle_key(key(KeyCode::Char('y'))));

    let (plane, caller, _root, _theme) = control_plane("app-quit-ctrl");
    let mut ctrl_c = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    assert!(ctrl_c.handle_key(ctrl('c')));
    assert!(matches!(
        ctrl_c.overlay(),
        Some(Overlay::Quit {
            selected: QuitChoice::No,
            dirty_pages: 0
        })
    ));
    assert!(!ctrl_c.handle_key(ctrl('c')));
}

#[test]
fn live_registry_module_appears_without_restart() {
    let schema = json!({"type":"object","properties":{}});
    let fixture = FixtureModule::new(
        "live",
        "system",
        "System",
        "Live",
        99,
        &[("main", "Live Main", 10)],
        fixture_capabilities("live", false, schema),
        json!({}),
        |_draft, _page| {
            simple_view(
                "Live Main",
                vec![node(
                    "status",
                    ViewNodeKind::ReadOnly,
                    "Status",
                    json!("live"),
                )],
            )
        },
    );
    let (plane, caller, _root, _theme) = control_plane("app-live");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    assert!(app.navigation().page("live", "main").is_none());
    fixture.install(app.plane_mut());
    assert!(app.poll_registry());
    assert!(app.navigation().page("live", "main").is_some());
    app.open_page("live", "main")
        .expect("open live module page");
}

#[test]
fn appearance_edit_plan_cancel_and_apply_flow() {
    let (plane, caller, _root, theme_path) = control_plane("app-appearance");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("appearance", "themes").expect("open themes");
    {
        let page = page(&app);
        assert_eq!(
            page.focusables,
            vec![
                FocusItem::Field("theme_name".to_owned()),
                FocusItem::Field("theme_choice".to_owned()),
                FocusItem::Action("apply_theme".to_owned()),
                FocusItem::Discard,
            ]
        );
        let choice = &page.fields["theme_choice"].control;
        assert_eq!(
            choice.options(),
            raven_theme::Palette::builtin_names()
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        );
        assert_eq!(choice.choice_value(), "ravenbsd");
    }

    // Focus choice, select `mono`, commit through its binding.
    press(&mut app, KeyCode::Down);
    assert_eq!(page(&app).focus, 1);
    press(&mut app, KeyCode::Right);
    assert_eq!(
        page(&app).fields["theme_choice"].control.choice_value(),
        "mono"
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        page(&app).fields["theme_choice"].control.choice_value(),
        "mono"
    );
    assert_eq!(
        page(&app).view_result.state["name"],
        json!("ravenbsd"),
        "editing stays local until a form submit"
    );

    // Plan preview flushes the local edit, then explicit cancel persists nothing.
    press(&mut app, KeyCode::Char('p'));
    match app.overlay() {
        Some(Overlay::Plan(overlay)) => {
            assert!(!overlay.plan.diff.is_empty());
            assert_eq!(overlay.plan.base_revision, page(&app).revision);
        }
        other => panic!("expected plan overlay, got {}", overlay_name(other)),
    }
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay().is_none());
    assert!(!theme_path.exists());
    assert!(page(&app).is_dirty(), "plan cancel leaves changes pending");

    // Leaving a dirty page parks its session and draft in the dirty map.
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.screen(), Screen::Browser));
    assert!(!theme_path.exists());
    assert!(
        app.dirty_pages
            .contains_key(&("appearance".to_owned(), "themes".to_owned()))
    );

    // Reopening restores the changed draft, then explicit apply clears it.
    app.open_page("appearance", "themes")
        .expect("reopen themes");
    assert_eq!(page(&app).focus, 1);
    assert_eq!(
        page(&app).fields["theme_choice"].control.choice_value(),
        "mono"
    );
    assert!(page(&app).is_dirty());
    press(&mut app, KeyCode::Char('a'));
    assert!(
        matches!(app.overlay(), Some(Overlay::ApplyAll(_))),
        "apply opens the global review popup"
    );
    assert!(!theme_path.exists(), "apply waits for popup confirmation");
    press(&mut app, KeyCode::Enter);
    match app.overlay() {
        Some(Overlay::TransactionDetail(summary)) => {
            assert_eq!(summary.state, TransactionState::Committed);
        }
        other => panic!(
            "expected committed transaction, got {}",
            overlay_name(other)
        ),
    }
    assert!(
        !page(&app).is_dirty(),
        "successful apply clears pending changes"
    );
    assert!(app.dirty_pages.is_empty());
    let text = std::fs::read_to_string(&theme_path).expect("theme written");
    assert!(text.contains("name = \"mono\""), "{text}");
}

#[test]
fn appearance_theme_list_previews_instantly_and_reverts_or_persists() {
    use raven_theme::Palette;

    let (plane, caller, _root, theme_path) = control_plane("app-theme-preview");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    )
    .with_theme_reload(theme_path.clone(), true);
    app.open_page("appearance", "themes").expect("themes");
    {
        let page = page(&app);
        match &page.fields["theme_choice"].control {
            crate::view::FieldControl::ChoiceList { options, selected } => {
                assert_eq!(
                    options,
                    &Palette::builtin_names()
                        .iter()
                        .map(|name| (*name).to_owned())
                        .collect::<Vec<_>>()
                );
                assert_eq!(*selected, 0);
            }
            _ => panic!("expected list control"),
        }
    }
    let mono = DashboardTheme::from_palette(&Palette::mono());
    let saved = DashboardTheme::default();

    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    assert_eq!(
        page(&app).fields["theme_choice"].control.choice_value(),
        "mono"
    );
    assert_eq!(page(&app).focus, 1, "list stays focused while moving");
    let _ = crate::render::render_buffer(&mut app, 100, 30);
    assert_eq!(*app.theme(), mono, "selection previews immediately");
    assert!(
        !theme_path.exists(),
        "preview does not write the theme file"
    );

    // Leaving the dirty page discards the preview until the page is reopened.
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.screen(), Screen::Browser));
    let _ = crate::render::render_buffer(&mut app, 100, 30);
    assert_eq!(*app.theme(), saved, "leaving restores the saved theme");
    app.open_page("appearance", "themes")
        .expect("reopen themes");
    let _ = crate::render::render_buffer(&mut app, 100, 30);
    assert_eq!(*app.theme(), mono, "parked draft restores preview");

    // Apply persists the theme and keeps the live theme in sync.
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Enter);
    assert!(theme_path.exists(), "apply writes the theme file");
    assert!(
        std::fs::read_to_string(&theme_path)
            .expect("theme file")
            .contains("mono")
    );
    let _ = crate::render::render_buffer(&mut app, 100, 30);
    assert_eq!(*app.theme(), mono);
}

#[test]
fn external_theme_file_changes_reload_the_running_ui() {
    use raven_theme::Palette;

    let (plane, caller, _root, theme_path) = control_plane("app-theme-reload");
    std::fs::create_dir_all(theme_path.parent().expect("parent")).expect("theme dir");
    std::fs::write(&theme_path, "[theme]\nname = \"ravenbsd\"\n").expect("initial theme");
    let initial = DashboardTheme::load_with_system(true, &theme_path);
    let mut app = App::new(plane, caller, ClientCapabilities::tui(), initial)
        .with_theme_reload(theme_path.clone(), true);
    std::fs::write(&theme_path, "[theme]\nname = \"nord\"\n").expect("changed theme");
    assert!(app.poll_theme_file(), "file change is detected");
    assert_eq!(*app.theme(), DashboardTheme::from_palette(&Palette::nord()));
    assert!(!app.poll_theme_file(), "unchanged file is not reloaded");
}

#[test]
fn dirty_state_tracks_real_edits_and_clears_after_apply() {
    let (plane, caller, _root, _theme) = control_plane("app-dirty-state");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("appearance", "themes").expect("open themes");
    assert!(!page(&app).is_dirty());
    // Cursor movement and focus changes do not dirty the page.
    for code in [
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Tab,
    ] {
        press(&mut app, code);
    }
    assert!(
        !page(&app).is_dirty(),
        "non-editing keys keep the page clean"
    );
    // Changing the choice dirties the page; committing the field keeps it dirty.
    press(&mut app, KeyCode::Right);
    assert!(page(&app).is_dirty());
    press(&mut app, KeyCode::Enter);
    assert!(
        page(&app).is_dirty(),
        "draft mutation stays pending until apply"
    );
    assert_eq!(
        page(&app).fields["theme_choice"].control.choice_value(),
        "mono"
    );
    assert_eq!(page(&app).view_result.state["name"], json!("ravenbsd"));

    // Plan preview flushes edits; cancel preserves dirty state, apply clears it.
    press(&mut app, KeyCode::Char('p'));
    press(&mut app, KeyCode::Esc);
    assert!(page(&app).is_dirty());
    press(&mut app, KeyCode::Char('a'));
    assert!(matches!(app.overlay(), Some(Overlay::ApplyAll(_))));
    assert!(page(&app).is_dirty());
    press(&mut app, KeyCode::Enter);
    assert!(!page(&app).is_dirty());
    assert!(app.dirty_pages.is_empty());
    assert!(matches!(
        app.overlay(),
        Some(Overlay::TransactionDetail(summary))
            if summary.state == TransactionState::Committed
    ));
}

#[test]
fn restoring_values_clears_dirty_indicator() {
    let schema = json!({"type":"object","properties":{}});
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", false, schema),
        json!({}),
        |_draft, _page| {
            simple_view(
                "Main",
                vec![node("note", ViewNodeKind::Text, "Note", json!(""))],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-dirty-restore-field");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    assert!(!page(&app).is_dirty());
    press(&mut app, KeyCode::Char('x'));
    assert!(page(&app).is_dirty(), "typed value marks page dirty");
    press(&mut app, KeyCode::Backspace);
    assert!(
        !page(&app).is_dirty(),
        "erasing back to empty restores clean state"
    );

    let (plane, caller, _root, _theme) = control_plane("app-dirty-restore-choice");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("appearance", "themes").expect("themes");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    assert!(page(&app).is_dirty());
    press(&mut app, KeyCode::Left);
    assert!(
        !page(&app).is_dirty(),
        "uncommitted choice revert restores clean state"
    );
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(page(&app).is_dirty());
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    assert!(
        !page(&app).is_dirty(),
        "committed draft revert restores clean state"
    );
}

#[test]
fn apply_all_popup_collects_and_applies_all_dirty_pages() {
    let schema = json!({"type":"object","properties":{"name":{"type":"string"}}});
    let alpha = FixtureModule::new(
        "alpha",
        "system",
        "System",
        "Alpha",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities("alpha", false, schema.clone()),
        json!({"name": "old-a"}),
        |draft, _page| {
            let name = draft["name"].as_str().unwrap_or("old-a");
            simple_view(
                "Main",
                vec![bound_text_node("name", "Name", name, "alpha.set", "name")],
            )
        },
    );
    let beta = FixtureModule::new(
        "beta",
        "network",
        "Network",
        "Beta",
        20,
        &[("main", "Main", 10)],
        fixture_capabilities("beta", false, schema),
        json!({"name": "old-b"}),
        |draft, _page| {
            let name = draft["name"].as_str().unwrap_or("old-b");
            simple_view(
                "Main",
                vec![bound_text_node("name", "Name", name, "beta.set", "name")],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-apply-all");
    alpha.install(&mut plane);
    beta.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("alpha", "main").expect("alpha");
    page_mut(&mut app)
        .fields
        .get_mut("name")
        .expect("alpha name")
        .control
        .set_text("new-a");
    assert!(page(&app).is_dirty());
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.screen(), Screen::Browser));

    app.open_page("beta", "main").expect("beta");
    page_mut(&mut app)
        .fields
        .get_mut("name")
        .expect("beta name")
        .control
        .set_text("new-b");
    press(&mut app, KeyCode::Enter);
    assert!(page(&app).is_dirty());
    assert_eq!(alpha.persistent(), json!({"name": "old-a"}));
    assert_eq!(beta.persistent(), json!({"name": "old-b"}));

    press_event(&mut app, ctrl('a'));
    assert!(matches!(app.overlay(), Some(Overlay::ApplyAll(_))));
    let buf = crate::render::render_buffer(&mut app, 100, 30);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 30));
    for needle in [
        "Apply all changes",
        "Network > Main",
        "System > Main",
        "Name:",
        "old-b",
        "new-b",
        "old-a",
        "new-a",
        "→",
    ] {
        assert!(
            text.contains(needle),
            "missing `{needle}` in apply-all popup:\n{text}"
        );
    }
    assert_eq!(alpha.persistent(), json!({"name": "old-a"}));
    assert_eq!(beta.persistent(), json!({"name": "old-b"}));

    // Drilldown collapse hides the selected page entries; expand shows them again.
    press(&mut app, KeyCode::Left);
    let buf = crate::render::render_buffer(&mut app, 100, 30);
    let collapsed = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 30));
    assert!(!collapsed.contains("old-b"), "{collapsed}");
    assert!(collapsed.contains("old-a"), "{collapsed}");
    press(&mut app, KeyCode::Right);
    let buf = crate::render::render_buffer(&mut app, 100, 30);
    let expanded = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 30));
    assert!(
        expanded.contains("old-b") && expanded.contains("new-b"),
        "{expanded}"
    );

    // Cancel keeps all dirty state and pending changes.
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay().is_none());
    assert!(page(&app).is_dirty());
    assert!(
        app.dirty_pages
            .contains_key(&("alpha".to_owned(), "main".to_owned()))
    );
    assert_eq!(alpha.persistent(), json!({"name": "old-a"}));
    assert_eq!(beta.persistent(), json!({"name": "old-b"}));

    // Confirming applies everything through one coordinated transaction.
    press_event(&mut app, ctrl('a'));
    assert!(matches!(app.overlay(), Some(Overlay::ApplyAll(_))));
    press(&mut app, KeyCode::Enter);
    match app.overlay() {
        Some(Overlay::TransactionDetail(summary)) => {
            assert_eq!(summary.state, TransactionState::Committed);
            assert!(summary.classes.contains(&"alpha".to_owned()));
            assert!(summary.classes.contains(&"beta".to_owned()));
        }
        other => panic!(
            "expected coordinated transaction, got {}",
            overlay_name(other)
        ),
    }
    assert_eq!(alpha.persistent(), json!({"name": "new-a"}));
    assert_eq!(beta.persistent(), json!({"name": "new-b"}));
    assert!(!page(&app).is_dirty());
    assert!(app.dirty_pages.is_empty());
}

#[test]
fn apply_all_popup_formats_values_and_redacts_secrets() {
    let schema = json!({
        "type":"object",
        "properties":{
            "name":{"type":"string"},
            "flag":{"type":"boolean"},
            "token":{"type":"string"}
        }
    });
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", false, schema),
        json!({"name": "", "flag": false, "token": "secret"}),
        |draft, _page| {
            let name = draft["name"].as_str().unwrap_or("").to_owned();
            let flag = draft["flag"].as_bool().unwrap_or(false);
            let token = draft["token"].as_str().unwrap_or("secret").to_owned();
            let mut flag_node = node("flag", ViewNodeKind::Boolean, "Enable", json!(flag));
            flag_node.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability": "fixture.set", "argument": "flag"}),
            );
            let mut token_node = node("token", ViewNodeKind::Secret, "Token", json!(token));
            token_node.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability": "fixture.set", "argument": "token"}),
            );
            simple_view(
                "Main",
                vec![
                    bound_text_node("name", "Name", &name, "fixture.set", "name"),
                    flag_node,
                    token_node,
                ],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-apply-all-format");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    {
        let page = page_mut(&mut app);
        page.fields
            .get_mut("name")
            .expect("name")
            .control
            .set_text("hello");
        page.fields
            .get_mut("flag")
            .expect("flag")
            .control
            .set_bool(true);
        page.fields
            .get_mut("token")
            .expect("token")
            .control
            .set_text("changed-secret");
    }
    press_event(&mut app, ctrl('a'));
    assert!(matches!(app.overlay(), Some(Overlay::ApplyAll(_))));
    let buf = crate::render::render_buffer(&mut app, 100, 30);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 30));
    for needle in [
        "Name: (empty) → hello",
        "Enable: off → on",
        "Token: •••••• → ••••••",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    assert!(!text.contains("changed-secret"), "{text}");
    assert!(!text.contains("secret"), "{text}");
    press(&mut app, KeyCode::Esc);
}

#[test]
fn dirty_quit_dialog_offers_apply_and_warns_about_discarding() {
    let (plane, caller, _root, theme_path) = control_plane("app-quit-dirty-apply");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("appearance", "themes").expect("themes");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(app.active_page_dirty());
    assert!(press_event(&mut app, ctrl('c')));
    assert!(matches!(
        app.overlay(),
        Some(Overlay::Quit {
            selected: QuitChoice::No,
            dirty_pages: 1
        })
    ));
    let buf = crate::render::render_buffer(&mut app, 100, 30);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 30));
    assert!(
        text.contains("! Quitting will discard all unapplied changes."),
        "{text}"
    );
    assert!(
        text.contains("Yes") && text.contains("No") && text.contains("Apply"),
        "{text}"
    );

    // From default No, Right selects Apply; Apply runs the same global ^A flow.
    press(&mut app, KeyCode::Right);
    assert!(matches!(
        app.overlay(),
        Some(Overlay::Quit {
            selected: QuitChoice::Apply,
            dirty_pages: 1
        })
    ));
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.overlay(), Some(Overlay::ApplyAll(_))));
    assert!(!theme_path.exists(), "apply waits for popup confirmation");
    let keep_running = press(&mut app, KeyCode::Enter);
    assert!(!keep_running, "successful apply from quit flow quits");
    let text = std::fs::read_to_string(&theme_path).expect("theme written");
    assert!(text.contains("name = \"mono\""), "{text}");

    // No/Esc stays; Yes discards without applying.
    let (plane, caller, _root, theme_path) = control_plane("app-quit-dirty-discard");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("appearance", "themes").expect("themes");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    press_event(&mut app, ctrl('c'));
    assert!(press(&mut app, KeyCode::Char('n')));
    assert!(app.overlay().is_none());
    assert!(app.active_page_dirty());
    press_event(&mut app, ctrl('c'));
    assert!(!press(&mut app, KeyCode::Char('y')));
    assert!(!theme_path.exists());

    // Parking a dirty page still triggers the warning from the browser.
    let (plane, caller, _root, _theme) = control_plane("app-quit-dirty-parked");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("appearance", "themes").expect("themes");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.screen(), Screen::Browser));
    assert!(press(&mut app, KeyCode::Char('q')));
    assert!(matches!(
        app.overlay(),
        Some(Overlay::Quit {
            selected: QuitChoice::No,
            dirty_pages: 1
        })
    ));
    assert!(press(&mut app, KeyCode::Esc));
    assert!(app.overlay().is_none());
}

#[test]
fn discard_button_resets_active_panel_and_other_dirty_pages_survive() {
    let schema = json!({"type":"object","properties":{"name":{"type":"string"}}});
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", false, schema),
        json!({"name": "old"}),
        |draft, _page| {
            let name = draft["name"].as_str().unwrap_or("old");
            simple_view(
                "Main",
                vec![bound_text_node("name", "Name", name, "fixture.set", "name")],
            )
        },
    );
    let (mut plane, caller, _root, theme_path) = control_plane("app-discard");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("fixture");
    page_mut(&mut app)
        .fields
        .get_mut("name")
        .expect("fixture name")
        .control
        .set_text("changed");
    press(&mut app, KeyCode::Enter);
    assert!(page(&app).is_dirty());
    press(&mut app, KeyCode::Esc);
    assert!(
        app.dirty_pages
            .contains_key(&("fixture".to_owned(), "main".to_owned()))
    );

    app.open_page("appearance", "themes").expect("themes");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(page(&app).is_dirty());
    assert_eq!(
        page(&app).fields["theme_choice"].control.choice_value(),
        "mono"
    );
    assert_eq!(page(&app).view_result.state["name"], json!("ravenbsd"));
    // Focus order: fields -> view action -> Discard.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Discard)
    );
    press(&mut app, KeyCode::Enter);
    assert!(!page(&app).is_dirty(), "Discard resets active page");
    assert_eq!(
        page(&app).view_result.state["name"],
        json!("ravenbsd"),
        "session draft is restored to baseline"
    );
    assert_eq!(
        page(&app).fields["theme_choice"].control.choice_value(),
        "ravenbsd"
    );
    assert!(
        app.dirty_pages
            .contains_key(&("fixture".to_owned(), "main".to_owned())),
        "other parked dirty pages remain dirty"
    );
    assert!(!theme_path.exists());
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.screen(), Screen::Browser));
    assert!(
        app.dirty_pages
            .contains_key(&("fixture".to_owned(), "main".to_owned()))
    );
    assert!(
        !app.dirty_pages
            .contains_key(&("appearance".to_owned(), "themes".to_owned()))
    );

    // Reopening the parked fixture page and discarding clears its marker too.
    app.open_page("fixture", "main").expect("reopen fixture");
    assert!(page(&app).is_dirty());
    assert_eq!(page(&app).fields["name"].control.text(), "changed");
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Discard)
    );
    press(&mut app, KeyCode::Enter);
    assert!(!page(&app).is_dirty());
    assert_eq!(page(&app).fields["name"].control.text(), "old");
    assert_eq!(page(&app).view_result.state["name"], json!("old"));
    assert!(app.dirty_pages.is_empty());
}

#[test]
fn discard_on_clean_panel_is_a_noop() {
    let (plane, caller, _root, _theme) = control_plane("app-discard-clean");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("appearance", "themes").expect("themes");
    // theme_name -> theme_choice -> apply_theme -> Discard
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Discard)
    );
    press(&mut app, KeyCode::Enter);
    assert!(!page(&app).is_dirty());
    assert!(app.overlay().is_none());
    assert_eq!(page(&app).view_result.state["name"], json!("ravenbsd"));
}

fn overlay_name(overlay: Option<&Overlay>) -> &'static str {
    match overlay {
        None => "none",
        Some(Overlay::Search(_)) => "search",
        Some(Overlay::Help) => "help",
        Some(Overlay::Plan(_)) => "plan",
        Some(Overlay::TransactionDetail(_)) => "transaction",
        Some(Overlay::Transactions(_)) => "transactions",
        Some(Overlay::OperationDetail(_)) => "operation",
        Some(Overlay::Operations(_)) => "operations",
        Some(Overlay::Capabilities(_)) => "capabilities",
        Some(Overlay::Schema(_)) => "schema",
        Some(Overlay::Calendar(_)) => "calendar",
        Some(Overlay::Choice(_)) => "choice",
        Some(Overlay::ApplyAll(_)) => "apply-all",
        Some(Overlay::Quit { .. }) => "quit",
        Some(Overlay::Result { .. }) => "result",
        Some(Overlay::Error { .. }) => "error",
    }
}

#[test]
fn required_unsupported_feature_refuses_page_and_preserves_state() {
    let schema = json!({"type":"object","properties":{"value":{"type":"string"}}});
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10), ("future", "Future", 20)],
        fixture_capabilities("fixture", false, schema),
        json!({"value": "keep"}),
        |draft, page_id| {
            if page_id == "future" {
                let mut future = node(
                    "future_widget",
                    ViewNodeKind::Section,
                    "Future",
                    json!(null),
                );
                future.required = Some(vec!["view.hologram".to_owned()]);
                return simple_view("Future", vec![future]);
            }
            let value = draft["value"].as_str().unwrap_or("keep");
            simple_view(
                "Main",
                vec![bound_text_node(
                    "value",
                    "Value",
                    value,
                    "fixture.set",
                    "value",
                )],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-unsupported");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main page");
    let before_revision = set_draft_revision(page(&app));
    let before_state = page(&app).view_result.state.clone();
    let error = app
        .open_page("fixture", "future")
        .expect_err("unsupported future page");
    assert_eq!(error.code, ErrorCode::UnsupportedView);
    assert_eq!(page(&app).title, "Main");
    assert_eq!(page(&app).view_result.state, before_state);
    assert_eq!(set_draft_revision(page(&app)), before_revision);
    match app.overlay() {
        Some(Overlay::Error { code, message }) => {
            assert_eq!(code, "EUNSUPPORTEDVIEW");
            assert!(!message.is_empty(), "error dialog should include a message");
        }
        other => panic!("expected error dialog, got {}", overlay_name(other)),
    }
    assert!(fixture.log_entries().is_empty());
    assert_eq!(fixture.persistent(), json!({"value": "keep"}));
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay().is_none(), "Enter closes the error dialog");
}

#[test]
fn optional_fallback_view_uses_declared_fallback() {
    let schema = json!({"type":"object","properties":{}});
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("pages", "Pages", 10)],
        fixture_capabilities("fixture", false, schema),
        json!({}),
        |_draft, _page| {
            let mut fallback = node(
                "ports_list",
                ViewNodeKind::List,
                "Ports",
                json!(["eth0", "eth1"]),
            );
            fallback.label = Some("Ports".to_owned());
            let mut table = node("ports_table", ViewNodeKind::Table, "Ports table", json!([]));
            table.required = Some(vec!["view.table".to_owned()]);
            table.fallback = Some(Box::new(fallback));
            simple_view("Pages", vec![table])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-fallback");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui().without("view.table"),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "pages").expect("fallback page");
    assert_eq!(page(&app).view.nodes.len(), 1);
    assert_eq!(page(&app).view.nodes[0].id, "ports_list");
    assert_eq!(page(&app).view.nodes[0].kind, ViewNodeKind::List);
    let buf = crate::render::render_buffer(&mut app, 100, 24);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 24));
    assert!(text.contains("eth0"), "{text}");
}

#[test]
fn slider_rows_align_readouts_and_equal_width_buttons_on_console() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let active = Arc::new(AtomicBool::new(false));
    let busy = active.clone();
    use raven_setup::sdk::view::{SLIDER_EXTENSION, SLIDER_FEATURE};
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", false, json!({"type":"object","properties":{}})),
        json!({}),
        move |_, _| {
            let mut choice = node(
                "destination",
                ViewNodeKind::Choice,
                "Destination:",
                json!("Local"),
            );
            choice.required = Some(vec!["view.choice.dropdown".into()]);
            choice
                .extensions
                .insert(OPTIONS_EXTENSION.into(), json!(["Local"]));
            choice
                .extensions
                .insert(DROPDOWN_EXTENSION.into(), json!(true));
            let mut fields = vec![choice];
            for (id, label, n) in [
                ("a", "First control", 80),
                ("b", "Second", 81),
                ("c", "Total", 100),
            ] {
                let mut field = node(id, ViewNodeKind::Numeric, "Hidden label", json!(n));
                let mut button = raven_setup::sdk::view::action_node(
                    format!("check_{id}"),
                    label,
                    "fixture.set",
                    Some(json!({})),
                )
                .unwrap();
                button
                    .extensions
                    .insert(INLINE_ACTION_EXTENSION.into(), json!(true));
                button.extensions.insert(
                    raven_setup::sdk::view::PREVIEW_EXTENSION.into(),
                    json!(true),
                );
                button.required = Some(vec![raven_setup::sdk::view::PREVIEW_FEATURE.into()]);
                if id == "a" && busy.load(Ordering::Relaxed) {
                    button.extensions.insert(
                        raven_setup::sdk::view::BUSY_CAPTION_EXTENSION.into(),
                        json!("Working..."),
                    );
                }
                field.children.push(button);
                field.required = Some(vec![SLIDER_FEATURE.into()]);
                field.extensions.insert(
                    SLIDER_EXTENSION.into(),
                    json!({"min":0,"max":100,"step":1,"suffix":"%"}),
                );
                fields.push(field);
            }
            simple_view("Main", fields)
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("slider-layout");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").unwrap();
    for width in [80, 102, 132] {
        let buf = crate::render::render_buffer(&mut app, width, 30);
        let rows = buffer_rows(&buf, buf.area);
        assert!(rows.iter().any(|r| r.contains("Local") && r.contains('▼')));
        assert!(!rows.iter().any(|r| r.contains("Hidden label")));
        for (label, percent) in [
            ("First control", "80%"),
            ("Second", "81%"),
            ("Total", "100%"),
        ] {
            let y = rows.iter().position(|r| r.contains(label)).unwrap();
            let row = &rows[y];
            let x = width - 3 - 17;
            let left = (width / 4).clamp(26, 34) + 3;
            assert_eq!(char_col(row, "━"), usize::from(left));
            assert_eq!(buf[(width - 4, 2)].symbol(), "/");
            assert_eq!(buf[(width - 3, 2)].symbol(), " ");
            assert_eq!(buf[(left, 2)].symbol(), "M");
            assert_eq!(char_col(row, "%"), usize::from(x - 3), "{row}");
            assert!(
                row.contains(percent) && row.contains('┃') && !row.contains('⚪'),
                "{row}"
            );
            let bg = buf[(x, y as u16)].bg;
            assert_ne!(bg, buf[(x - 1, y as u16)].bg);
            assert!((x..x + 17).all(|c| buf[(c, y as u16)].bg == bg));
            assert_ne!(bg, buf[(x + 17, y as u16)].bg);
        }
    }
    active.store(true, Ordering::Relaxed);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert_eq!(fixture.call_count("preview"), 1);
    let buf = crate::render::render_buffer(&mut app, 102, 30);
    assert!(buffer_text(&buf, buf.area).contains("Working..."));
    assert_eq!(page(&app).fields["a"].control.text(), "81");
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        app.current_focus(),
        Some(FocusItem::Action("check_a".into()))
    );
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(fixture.call_count("preview"), 2);
    active.store(false, Ordering::Relaxed);
    if let Screen::Page(p) = &mut app.screen {
        p.last_caption_poll = None;
    }
    assert!(app.tick());
    let buf = crate::render::render_buffer(&mut app, 102, 30);
    assert!(buffer_text(&buf, buf.area).contains("First control"));
    assert_eq!(page(&app).fields["a"].control.text(), "81");
}

#[test]
fn opt_in_slider_previews_without_applying_and_releases_on_discard() {
    use raven_setup::sdk::view::{
        PREVIEW_EXTENSION, PREVIEW_FEATURE, SLIDER_EXTENSION, SLIDER_FEATURE,
    };
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities(
            "fixture",
            false,
            json!({"type":"object","properties":{"level":{"type":"integer"}}}),
        ),
        json!({"level":20}),
        |draft, _| {
            let mut field = node(
                "level",
                ViewNodeKind::Numeric,
                "Level",
                draft["level"].clone(),
            );
            field.required = Some(vec![SLIDER_FEATURE.into(), PREVIEW_FEATURE.into()]);
            field
                .extensions
                .insert(SLIDER_EXTENSION.into(), json!({"min":0,"max":100,"step":5}));
            field
                .extensions
                .insert(PREVIEW_EXTENSION.into(), json!(true));
            field.extensions.insert(
                BINDING_EXTENSION.into(),
                json!({"capability":"fixture.set","argument":"level"}),
            );
            simple_view("Main", vec![field])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("live-field");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").unwrap();
    press(&mut app, KeyCode::Right);
    assert_eq!(page(&app).fields["level"].control.text(), "25");
    assert_eq!(fixture.call_count("preview"), 1);
    assert_eq!(fixture.call_count("apply"), 0);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(fixture.call_count("release"), 1);
    assert_eq!(page(&app).fields["level"].control.text(), "20");
}

#[test]
fn form_editing_is_local_until_apply_and_never_reloads_the_module() {
    let schema = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "flag": {"type": "boolean"},
            "mode": {"type": "string"}
        }
    });
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", false, schema),
        json!({"name": "old", "flag": false, "mode": "a"}),
        |draft, _page| {
            let name = draft["name"].as_str().unwrap_or("old");
            let flag = draft["flag"].as_bool().unwrap_or(false);
            let mode = draft["mode"].as_str().unwrap_or("a");
            let mut flag_node = node("flag", ViewNodeKind::Boolean, "Flag", json!(flag));
            flag_node.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability": "fixture.set", "argument": "flag"}),
            );
            let mut mode_node = node("mode", ViewNodeKind::Choice, "Mode", json!(mode));
            mode_node.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability": "fixture.set", "argument": "mode"}),
            );
            mode_node
                .extensions
                .insert(crate::view::OPTIONS_EXTENSION.to_owned(), json!(["a", "b"]));
            simple_view(
                "Main",
                vec![
                    bound_text_node("name", "Name", name, "fixture.set", "name"),
                    flag_node,
                    mode_node,
                ],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-local-form");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("open page");
    assert_eq!(fixture.call_count("probe"), 1);
    assert_eq!(fixture.call_count("view"), 1);
    assert_eq!(fixture.call_count("validate"), 1);
    fixture.reset_calls();

    // Typing, focusing, toggling and choosing all stay local.
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    for name in ["probe", "view", "validate", "invoke", "plan", "apply"] {
        assert_eq!(
            fixture.call_count(name),
            0,
            "`{name}` must not run during local form editing"
        );
    }
    assert!(fixture.log_entries().is_empty());
    assert!(page(&app).is_dirty());
    assert_eq!(page(&app).fields["name"].control.text(), "oldx");
    assert_eq!(page(&app).fields["flag"].control.bool_value(), true);
    assert_eq!(page(&app).fields["mode"].control.choice_value(), "b");

    // Apply flushes the staged form in one configure call per capability.
    press_event(&mut app, ctrl('a'));
    assert!(matches!(app.overlay(), Some(Overlay::ApplyAll(_))));
    assert_eq!(fixture.call_count("invoke"), 1);
    assert!(
        !fixture
            .log_entries()
            .contains(&"invoke:fixture.status".to_owned())
    );
    press(&mut app, KeyCode::Enter);
    assert!(!app.active_page_dirty());
    assert_eq!(
        fixture.persistent(),
        json!({"name": "oldx", "flag": true, "mode": "b"})
    );
    assert!(fixture.call_count("view") >= 1);
}

#[test]
fn calendar_popup_edits_datetime_fields_locally_and_applies_together() {
    let schema = json!({
        "type": "object",
        "properties": {
            "date": {"type": "string"},
            "time": {"type": "string"},
            "timezone": {"type": "string"}
        }
    });
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", false, schema),
        json!({"date": "2026-12-26", "time": "10:30:00", "timezone": "Europe/Helsinki"}),
        |draft, _page| {
            let picker = json!({
                "kind": "datetime",
                "date_field": "date",
                "time_field": "time",
                "context_field": "timezone",
                "today": "2026-12-26"
            });
            let mut date = bound_text_node(
                "date",
                "Date",
                draft["date"].as_str().unwrap_or("2026-12-26"),
                "fixture.set",
                "date",
            );
            date.help = Some("Enter opens calendar".to_owned());
            date.extensions
                .insert(PICKER_EXTENSION.to_owned(), picker.clone());
            let mut time = bound_text_node(
                "time",
                "Time",
                draft["time"].as_str().unwrap_or("10:30:00"),
                "fixture.set",
                "time",
            );
            time.extensions.insert(PICKER_EXTENSION.to_owned(), picker);
            simple_view(
                "Main",
                vec![
                    date,
                    time,
                    bound_text_node(
                        "timezone",
                        "Time zone",
                        draft["timezone"].as_str().unwrap_or("UTC"),
                        "fixture.set",
                        "timezone",
                    ),
                ],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-calendar-popup");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("open page");
    fixture.reset_calls();
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.overlay(), Some(Overlay::Calendar(_))));
    let theme = *app.theme();
    let buf = crate::render::render_buffer(&mut app, 100, 32);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 32));
    for needle in [
        "Date & time",
        "December 2026",
        "Mo Tu We Th Fr Sa Su",
        "Time   10 : 30 : 00",
        "Europe/Helsinki",
        "OK",
        "Cancel",
    ] {
        assert!(
            text.contains(needle),
            "missing `{needle}` in popup:\n{text}"
        );
    }
    let rows = crate::test_support::buffer_rows(&buf, ratatui::layout::Rect::new(0, 0, 100, 32));
    let button_y = rows
        .iter()
        .position(|row| row.contains("OK") && row.contains("Cancel"))
        .expect("button row");
    let cancel_x = char_col(&rows[button_y], "Cancel") as u16;
    assert_eq!(
        buf.cell((cancel_x, button_y as u16)).expect("cancel").bg,
        theme.divider,
        "calendar buttons use the standard dialog button style"
    );
    // BackTab from Calendar reaches Cancel; focused button uses the standard primary fill.
    press(&mut app, KeyCode::BackTab);
    let buf = crate::render::render_buffer(&mut app, 100, 32);
    let rows = crate::test_support::buffer_rows(&buf, ratatui::layout::Rect::new(0, 0, 100, 32));
    let button_y = rows
        .iter()
        .position(|row| row.contains("OK") && row.contains("Cancel"))
        .expect("button row");
    let cancel_x = char_col(&rows[button_y], "Cancel") as u16;
    assert_eq!(
        buf.cell((cancel_x, button_y as u16))
            .expect("focused cancel")
            .bg,
        theme.primary
    );
    press(&mut app, KeyCode::Tab);
    assert_eq!(fixture.call_count("invoke"), 0);

    // Right -> 27 Dec; Tab -> month; type 03; Tab -> year; type 1990; time -> 09:45:59.
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char('0'));
    press(&mut app, KeyCode::Char('3'));
    press(&mut app, KeyCode::Tab);
    for digit in ['1', '9', '9', '0'] {
        press(&mut app, KeyCode::Char(digit));
    }
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char('4'));
    press(&mut app, KeyCode::Char('5'));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay().is_none());
    assert_eq!(page(&app).fields["date"].control.text(), "1990-03-27");
    assert_eq!(page(&app).fields["time"].control.text(), "09:45:59");
    assert!(page(&app).is_dirty());
    assert_eq!(fixture.call_count("invoke"), 0, "picker stays local");
    assert_eq!(fixture.call_count("view"), 0);
    assert_eq!(fixture.call_count("probe"), 0);

    // Escape cancels without changing fields.
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.overlay(), Some(Overlay::Calendar(_))));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay().is_none());
    assert_eq!(page(&app).fields["date"].control.text(), "1990-03-27");
    assert_eq!(fixture.call_count("invoke"), 0);

    press_event(&mut app, ctrl('a'));
    assert!(matches!(app.overlay(), Some(Overlay::ApplyAll(_))));
    assert_eq!(fixture.call_count("invoke"), 1);
    press(&mut app, KeyCode::Enter);
    assert!(!page(&app).is_dirty());
    assert_eq!(
        fixture.persistent(),
        json!({"date": "1990-03-27", "time": "09:45:59", "timezone": "Europe/Helsinki"})
    );
}

#[test]
fn long_choice_field_opens_glamour_list_with_slash_filter() {
    let schema = json!({"type": "object", "properties": {"timezone": {"type": "string"}}});
    let options = json!([
        "UTC",
        "Europe/Helsinki",
        "Europe/London",
        "Europe/Berlin",
        "Europe/Paris",
        "America/New_York",
        "America/Chicago",
        "America/Los_Angeles",
        "Asia/Tokyo",
        "Asia/Shanghai",
        "Australia/Sydney",
        "Pacific/Auckland"
    ]);
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", false, schema),
        json!({"timezone": "UTC"}),
        move |draft, _page| {
            let mut timezone = node(
                "timezone",
                ViewNodeKind::Choice,
                "Time zone",
                json!(draft["timezone"].as_str().unwrap_or("UTC")),
            );
            timezone.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability": "fixture.set", "argument": "timezone"}),
            );
            timezone
                .extensions
                .insert(crate::view::OPTIONS_EXTENSION.to_owned(), options.clone());
            simple_view("Main", vec![timezone])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-choice-filter");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("open page");
    fixture.reset_calls();
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.overlay(), Some(Overlay::Choice(_))));
    let buf = crate::render::render_buffer(&mut app, 100, 32);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 32));
    assert!(text.contains("Time zone"), "{text}");
    assert!(text.contains("Europe/Helsinki"), "{text}");
    assert!(text.contains("/") && text.contains("filter"), "{text}");

    // `/` enters filter mode; filtering narrows the list; Enter accepts filter.
    press(&mut app, KeyCode::Char('/'));
    for character in "hels".chars() {
        press(&mut app, KeyCode::Char(character));
    }
    let buf = crate::render::render_buffer(&mut app, 100, 32);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 32));
    assert!(text.contains("Filter:"), "{text}");
    assert!(text.contains("hels"), "{text}");
    assert!(text.contains("Europe/Helsinki"), "{text}");
    assert!(!text.contains("America/New_York"), "{text}");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.overlay(), Some(Overlay::Choice(_))));
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay().is_none());
    assert_eq!(
        page(&app).fields["timezone"].control.choice_value(),
        "Europe/Helsinki"
    );
    assert!(page(&app).is_dirty());
    assert_eq!(fixture.call_count("invoke"), 0);
    assert_eq!(fixture.call_count("view"), 0);
}

#[test]
fn form_validation_blocks_invoke_until_valid() {
    let schema = json!({
        "type": "object",
        "properties": {"mtu": {"type": "integer"}},
        "required": ["mtu"]
    });
    let fixture = FixtureModule::new(
        "fixture",
        "network",
        "Network",
        "Fixture",
        20,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", false, schema),
        json!({"mtu": 1500}),
        |draft, _page| {
            let mtu = draft["mtu"].as_i64().unwrap_or(1500);
            let mut node = node("mtu", ViewNodeKind::Numeric, "MTU", json!(mtu));
            node.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability": "fixture.set", "argument": "mtu"}),
            );
            simple_view("Main", vec![node])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-validation");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    assert_eq!(
        page(&app).focusables,
        vec![FocusItem::Field("mtu".to_owned()), FocusItem::Discard]
    );
    let revision = set_draft_revision(page(&app));
    page_mut(&mut app)
        .fields
        .get_mut("mtu")
        .expect("mtu")
        .control
        .set_text("abc");
    press(&mut app, KeyCode::Enter);
    assert!(app.overlay().is_none(), "field validation stays inline");
    assert!(page(&app).fields["mtu"].error.is_some());
    assert!(fixture.log_entries().is_empty());
    assert_eq!(set_draft_revision(page(&app)), revision);
    assert_eq!(page(&app).view_result.state["mtu"], json!(1500));

    page_mut(&mut app)
        .fields
        .get_mut("mtu")
        .expect("mtu")
        .control
        .set_text("1400");
    press(&mut app, KeyCode::Enter);
    assert!(page(&app).fields["mtu"].error.is_none());
    assert!(
        fixture.log_entries().is_empty(),
        "field commit only validates locally; module runs on Apply"
    );
    assert_eq!(page(&app).view_result.state["mtu"], json!(1500));
    assert!(page(&app).is_dirty());
    press_event(&mut app, ctrl('a'));
    assert!(matches!(app.overlay(), Some(Overlay::ApplyAll(_))));
    assert!(
        fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.set")
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(page(&app).view_result.state["mtu"], json!(1400));
    assert!(matches!(
        app.overlay(),
        Some(Overlay::TransactionDetail(summary))
            if summary.state == TransactionState::Committed
    ));
}

fn confirmed_fixture(
    name: &str,
    clock: Option<ManualClock>,
) -> (App, FixtureModule, std::path::PathBuf) {
    let schema = json!({
        "type":"object",
        "properties":{"value":{"type":"string"}},
        "required":["value"]
    });
    let fixture = FixtureModule::new(
        "fixture",
        "security",
        "Security",
        "Fixture",
        30,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", true, schema),
        json!({"value": "a"}),
        |draft, _page| {
            let value = draft["value"].as_str().unwrap_or("a");
            simple_view(
                "Main",
                vec![bound_text_node(
                    "value",
                    "Value",
                    value,
                    "fixture.set",
                    "value",
                )],
            )
        },
    )
    .confirm_required(true);
    let root = crate::test_support::scratch_dir(name);
    let journal = root.join("journal");
    let mut config = ControlConfig::new(&journal);
    config.theme_path = root.join("theme.toml");
    let mut plane = match clock {
        Some(clock) => ControlPlane::with_clock(config, Box::new(clock)).expect("plane"),
        None => ControlPlane::new(config).expect("plane"),
    };
    plane.policy_mut().grant(
        "tester",
        raven_setup::auth::Grant::class("*", raven_setup::auth::Permission::ALL),
    );
    fixture.install(&mut plane);
    let caller = raven_setup::auth::Caller::new("tester");
    let app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    (app, fixture, root)
}

fn edit_and_apply(app: &mut App) {
    app.open_page("fixture", "main").expect("main");
    page_mut(app)
        .fields
        .get_mut("value")
        .expect("value")
        .control
        .set_text("b");
    press(app, KeyCode::Enter);
    press_event(app, ctrl('a'));
    assert!(
        matches!(app.overlay(), Some(Overlay::ApplyAll(_))),
        "Ctrl+A opens global apply review"
    );
    press(app, KeyCode::Enter);
    match app.overlay() {
        Some(Overlay::TransactionDetail(summary)) => {
            assert_eq!(summary.state, TransactionState::AwaitingConfirmation);
        }
        other => panic!(
            "expected awaiting confirmation, got {}",
            overlay_name(other)
        ),
    }
}

#[test]
fn confirmed_commit_requires_explicit_confirm() {
    let (mut app, fixture, _root) = confirmed_fixture("app-confirm", None);
    edit_and_apply(&mut app);
    assert_eq!(fixture.persistent(), json!({"value": "b"}));
    press(&mut app, KeyCode::Char('c'));
    match app.overlay() {
        Some(Overlay::TransactionDetail(summary)) => {
            assert_eq!(summary.state, TransactionState::Committed);
        }
        other => panic!("expected committed, got {}", overlay_name(other)),
    }
    assert!(
        fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "apply:fixture")
    );
}

#[test]
fn confirmed_commit_rolls_back_with_issued_token() {
    let (mut app, fixture, _root) = confirmed_fixture("app-rollback", None);
    edit_and_apply(&mut app);
    press(&mut app, KeyCode::Char('r'));
    match app.overlay() {
        Some(Overlay::TransactionDetail(summary)) => {
            assert_eq!(summary.state, TransactionState::RolledBack);
        }
        other => panic!("expected rolled back, got {}", overlay_name(other)),
    }
    assert_eq!(fixture.persistent(), json!({"value": "a"}));
    assert!(
        fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "compensate:fixture")
    );
}

#[test]
fn confirmed_commit_deadline_tick_rolls_back() {
    let clock = ManualClock::new(1_000);
    let (mut app, fixture, _root) = confirmed_fixture("app-timeout", Some(clock.clone()));
    edit_and_apply(&mut app);
    clock.advance(61);
    app.tick();
    match app.overlay() {
        Some(Overlay::TransactionDetail(summary)) => {
            assert_eq!(summary.state, TransactionState::RolledBack);
        }
        other => panic!(
            "expected rolled back after tick, got {}",
            overlay_name(other)
        ),
    }
    assert_eq!(fixture.persistent(), json!({"value": "a"}));
}

#[test]
fn confirmed_commit_reconnects_from_journal_after_restart() {
    let schema = json!({
        "type":"object",
        "properties":{"value":{"type":"string"}}
    });
    let fixture = FixtureModule::new(
        "fixture",
        "security",
        "Security",
        "Fixture",
        30,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", true, schema),
        json!({"value": "a"}),
        |draft, _page| {
            let value = draft["value"].as_str().unwrap_or("a");
            simple_view(
                "Main",
                vec![bound_text_node(
                    "value",
                    "Value",
                    value,
                    "fixture.set",
                    "value",
                )],
            )
        },
    )
    .confirm_required(true);
    let root = crate::test_support::scratch_dir("app-reconnect");
    let mut config = ControlConfig::new(root.join("journal"));
    config.theme_path = root.join("theme.toml");
    let mut plane = ControlPlane::new(config.clone()).expect("plane");
    plane.policy_mut().grant(
        "tester",
        raven_setup::auth::Grant::class("*", raven_setup::auth::Permission::ALL),
    );
    fixture.install(&mut plane);
    let caller = raven_setup::auth::Caller::new("tester");
    let mut app = App::new(
        plane,
        caller.clone(),
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    edit_and_apply(&mut app);
    let transaction_id = match app.overlay() {
        Some(Overlay::TransactionDetail(summary)) => summary.transaction_id.clone(),
        other => panic!("expected transaction, got {}", overlay_name(other)),
    };
    drop(app);

    let mut plane2 =
        ControlPlane::open_unrecovered(config, Box::new(raven_setup::control::SystemClock))
            .expect("restart plane");
    plane2.policy_mut().grant(
        "tester",
        raven_setup::auth::Grant::class("*", raven_setup::auth::Permission::ALL),
    );
    // A fresh backend instance stands in for the module reconnected to the journal.
    fixture.install(&mut plane2);
    plane2.recover().expect("recover journal");
    let mut app2 = App::new(
        plane2,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app2.open_transactions().expect("list transactions");
    match app2.overlay() {
        Some(Overlay::Transactions(list)) => {
            assert!(
                list.transactions
                    .iter()
                    .any(|tx| tx.transaction_id == transaction_id
                        && tx.state == TransactionState::AwaitingConfirmation)
            );
            assert_eq!(list.selected, 0);
        }
        other => panic!("expected transactions list, got {}", overlay_name(other)),
    }
    press(&mut app2, KeyCode::Enter);
    match app2.overlay() {
        Some(Overlay::TransactionDetail(summary)) => {
            assert_eq!(summary.transaction_id, transaction_id);
            assert_eq!(summary.state, TransactionState::AwaitingConfirmation);
        }
        other => panic!("expected detail, got {}", overlay_name(other)),
    }
    press(&mut app2, KeyCode::Char('c'));
    match app2.overlay() {
        Some(Overlay::TransactionDetail(summary)) => {
            assert_eq!(summary.state, TransactionState::Committed);
        }
        other => panic!("expected committed, got {}", overlay_name(other)),
    }
}

#[test]
fn operation_progress_renders_and_cancellation_refuses_non_cancellable_phase() {
    let (mut plane, caller, _root, _theme) = control_plane("app-operations");
    let op = plane
        .start_operation(&caller, "install", "fixture", vec!["running".to_owned()])
        .expect("start op");
    plane
        .update_operation(&op.id, "running", 3, 10, "items", Some("copying"))
        .expect("update op");
    let mut app = App::new(
        plane,
        caller.clone(),
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_operations().expect("open operations");
    match app.overlay() {
        Some(Overlay::Operations(list)) => assert_eq!(list.operations.len(), 1),
        other => panic!("expected operations list, got {}", overlay_name(other)),
    }
    press(&mut app, KeyCode::Enter);
    match app.overlay() {
        Some(Overlay::OperationDetail(status)) => {
            assert_eq!(status.id, op.id);
            assert_eq!(status.progress.done, 3);
        }
        other => panic!("expected operation detail, got {}", overlay_name(other)),
    }
    let buf = crate::render::render_buffer(&mut app, 100, 26);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 26));
    assert!(text.contains("30%"), "{text}");
    assert!(text.contains("copying"), "{text}");
    press(&mut app, KeyCode::Char('x'));
    let caller = app.caller().clone();
    let status = app
        .plane_mut()
        .get_operation(&caller, &op.id)
        .expect("get op");
    assert_eq!(
        status.state,
        raven_setup::operation::OperationState::Cancelled
    );
    match app.overlay() {
        Some(Overlay::OperationDetail(status)) => {
            assert_eq!(
                status.state,
                raven_setup::operation::OperationState::Cancelled
            );
        }
        other => panic!(
            "expected cancelled operation detail, got {}",
            overlay_name(other)
        ),
    }

    // Non-cancellable phase refuses honestly and leaves state running.
    let (mut plane2, caller2, _root2, _theme2) = control_plane("app-operations-refuse");
    let op2 = plane2
        .start_operation(&caller2, "install", "fixture", vec!["prepare".to_owned()])
        .expect("start op");
    plane2
        .update_operation(&op2.id, "apply", 5, 10, "items", Some("writing"))
        .expect("update op");
    let mut app2 = App::new(
        plane2,
        caller2.clone(),
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app2.open_operations().expect("open operations");
    press(&mut app2, KeyCode::Enter);
    press(&mut app2, KeyCode::Char('x'));
    match app2.overlay() {
        Some(Overlay::Error { code, message }) => {
            assert!(
                code.contains("EUNSUPPORTED") || message.contains("not accepted"),
                "unexpected refusal error: {code}: {message}"
            );
        }
        other => panic!("expected error dialog, got {}", overlay_name(other)),
    }
    let status = app2
        .plane_mut()
        .get_operation(&caller2, &op2.id)
        .expect("get op");
    assert_eq!(
        status.state,
        raven_setup::operation::OperationState::Running
    );
}

#[test]
fn capability_schema_form_validates_and_invokes() {
    let schema = json!({
        "type":"object",
        "properties":{"count":{"type":"integer","title":"Count"}},
        "required":["count"]
    });
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities("fixture", false, schema),
        json!({"count": 1}),
        |_draft, _page| {
            simple_view(
                "Main",
                vec![node(
                    "status",
                    ViewNodeKind::ReadOnly,
                    "Status",
                    json!("ready"),
                )],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-schema-form");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("main");
    press(&mut app, KeyCode::Char('f'));
    match app.overlay() {
        Some(Overlay::Capabilities(picker)) => {
            assert_eq!(picker.capabilities.len(), 2);
            // Select fixture.set (second capability after fixture.status).
            let selected = picker.selected;
            assert_eq!(picker.capabilities[selected].id, "fixture.status");
        }
        other => panic!("expected capability picker, got {}", overlay_name(other)),
    }
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    match &mut app.overlay {
        Some(Overlay::Schema(state)) => {
            assert!(state.form.set_text("count", "bad"));
        }
        other => panic!("expected schema form, got {}", overlay_name(other.as_ref())),
    }
    press_event(&mut app, ctrl('s'));
    assert!(fixture.log_entries().is_empty());
    match &mut app.overlay {
        Some(Overlay::Schema(state)) => {
            assert!(state.form.fields[0].error.is_some());
            assert!(state.form.error.is_some());
            assert!(state.form.set_text("count", "42"));
        }
        other => panic!(
            "schema form should stay open after validation error, got {}",
            overlay_name(other.as_ref())
        ),
    }
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char(' '));
    assert!(
        fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.set")
    );
    assert_eq!(page(&app).view_result.state["count"], json!(42));
}

#[test]
fn search_overlay_finds_capability_and_opens_schema_form() {
    let (plane, caller, _root, _theme) = control_plane("app-search");
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    press(&mut app, KeyCode::Char('/'));
    assert!(matches!(app.overlay(), Some(Overlay::Search(_))));
    for character in "themes.set".chars() {
        press(&mut app, KeyCode::Char(character));
    }
    press(&mut app, KeyCode::Enter); // accept filter
    press(&mut app, KeyCode::Enter); // open hit
    assert!(matches!(app.overlay(), Some(Overlay::Schema(_))));
    assert!(matches!(app.screen(), Screen::Page(_)));
}

fn services_like_fixture(name: &str) -> (App, FixtureModule, std::path::PathBuf) {
    let schema = json!({
        "type":"object",
        "properties":{
            "selected":{"type":"string"},
            "filter":{"type":"string"},
            "running":{"type":"boolean"}
        }
    });
    let capabilities = vec![
        query_capability("fixture.status", json!({"type":"object","properties":{}})),
        query_capability(
            "fixture.describe",
            json!({"type":"object","properties":{"name":{"type":"string"}}}),
        ),
        mutation_capability(
            "fixture.select",
            json!({"type":"object","properties":{"selected":{"type":"string"}}}),
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        ),
        mutation_capability(
            "fixture.filter",
            json!({"type":"object","properties":{"filter":{"type":"string"}}}),
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        ),
        mutation_capability(
            "fixture.action",
            schema,
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        ),
    ];
    let initial = json!({"selected":"logd","filter":"all","running":false});
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Services",
        10,
        &[("services", "Services", 10)],
        capabilities,
        initial,
        |draft, _page| {
            let selected = draft["selected"].as_str().unwrap_or("logd");
            let filter = draft["filter"].as_str().unwrap_or("all");
            let running = draft["running"].as_bool().unwrap_or(false);
            let mut summary = node(
                "services_summary",
                ViewNodeKind::Summary,
                "Services",
                json!(format!("2 services · filter={filter}")),
            );
            summary
                .extensions
                .insert(crate::view::SPACING_EXTENSION.to_owned(), json!("compact"));

            let mut filter_node = node("filter", ViewNodeKind::Choice, "Filter", json!(filter));
            filter_node.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability":"fixture.filter","argument":"filter"}),
            );
            filter_node.extensions.insert(
                crate::view::OPTIONS_EXTENSION.to_owned(),
                json!(["all", "running", "stopped", "enabled", "disabled"]),
            );
            filter_node
                .extensions
                .insert(crate::view::EPHEMERAL_EXTENSION.to_owned(), json!(true));
            filter_node
                .extensions
                .insert(crate::view::SPACING_EXTENSION.to_owned(), json!("compact"));

            let state = if running { "running" } else { "stopped" };
            let state_tone = if running { "success" } else { "accent" };
            let rows = json!([
                ["Service", "State", "Enabled"],
                [
                    {"text":"logd","tone":"accent"},
                    {"text":state,"tone":state_tone},
                    {"text":"enabled","tone":"success"}
                ],
                [
                    {"text":"syslogd","tone":"accent"},
                    {"text":"failed","tone":"error"},
                    {"text":"disabled","tone":"error"}
                ]
            ]);
            let mut table = node("table", ViewNodeKind::Table, "Table", rows);
            table.extensions.insert(
                crate::view::SELECTION_EXTENSION.to_owned(),
                json!({
                    "capability":"fixture.select",
                    "argument":"selected",
                    "key_column":0,
                    "selected":selected,
                    "info_capability":"fixture.describe",
                    "info_argument":"name",
                    "info_format":"markdown",
                    "ephemeral":true
                }),
            );
            table
                .extensions
                .insert(crate::view::SPACING_EXTENSION.to_owned(), json!("compact"));

            let mut detail = node(
                "selected_detail",
                ViewNodeKind::ReadOnly,
                "Selected",
                json!(selected),
            );
            detail
                .extensions
                .insert(crate::view::TONE_EXTENSION.to_owned(), json!("accent"));
            detail
                .extensions
                .insert(crate::view::SPACING_EXTENSION.to_owned(), json!("compact"));

            let mut info = node("info", ViewNodeKind::Action, "Info", json!(null));
            info.action = Some(raven_setup::session::ActionBinding {
                capability: "fixture.describe".to_owned(),
                arguments: Some(json!({"name": selected})),
            });
            info.extensions.insert(
                crate::view::RESULT_FORMAT_EXTENSION.to_owned(),
                json!("markdown"),
            );
            let mut start = node("start", ViewNodeKind::Action, "Start", json!(null));
            start.action = Some(raven_setup::session::ActionBinding {
                capability: "fixture.action".to_owned(),
                arguments: Some(json!({"running": true})),
            });
            start.extensions.insert(
                crate::view::IMMEDIATE_ACTION_EXTENSION.to_owned(),
                json!(true),
            );
            let mut stop = node("stop", ViewNodeKind::Action, "Stop", json!(null));
            stop.action = Some(raven_setup::session::ActionBinding {
                capability: "fixture.action".to_owned(),
                arguments: Some(json!({"running": false})),
            });
            stop.extensions.insert(
                crate::view::IMMEDIATE_ACTION_EXTENSION.to_owned(),
                json!(true),
            );
            let mut section = node(
                "main_section",
                ViewNodeKind::Section,
                "Services",
                json!(null),
            );
            section.children = vec![
                summary,
                filter_node,
                table,
                detail,
                node("actions", ViewNodeKind::Section, "Actions", json!(null)),
            ];
            section.children[4].children = vec![info, start, stop];
            View {
                title: Some("Services".to_owned()),
                nodes: vec![section],
            }
        },
    );
    let (mut plane, caller, root, _theme) = control_plane(name);
    fixture.install(&mut plane);
    let app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    (app, fixture, root)
}

#[test]
fn services_like_filter_select_info_and_immediate_action_flow() {
    let (mut app, fixture, _root) = services_like_fixture("app-services-ui");
    app.open_page("fixture", "services").expect("services page");
    assert_eq!(
        page(&app).focusables[0],
        FocusItem::Field("filter".to_owned())
    );
    assert_eq!(
        page(&app).focusables[1],
        FocusItem::Selection("table".to_owned())
    );
    assert!(
        page(&app)
            .focusables
            .contains(&FocusItem::Action("start".to_owned()))
    );

    // Ephemeral filter edits locally, then Enter commits the view query once.
    press(&mut app, KeyCode::Right);
    assert!(
        !fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.filter"),
        "changing a choice must not call the module"
    );
    assert_eq!(
        page(&app).fields["filter"].control.choice_value(),
        "running"
    );
    press(&mut app, KeyCode::Enter);
    assert!(
        fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.filter")
    );
    assert_eq!(page(&app).view_result.state["filter"], json!("running"));
    assert!(!app.active_page_dirty());
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Field("filter".to_owned()))
    );

    // Table selection moves through the bound capability without dirtying the page.
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Selection("table".to_owned()))
    );
    press(&mut app, KeyCode::Down);
    assert!(
        !fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.select"),
        "cursor movement must stay local without a module call"
    );
    let table = super::find_node(&page(&app).view, "table").expect("table");
    let selection = table
        .extensions
        .get(crate::view::SELECTION_EXTENSION)
        .expect("selection");
    assert_eq!(selection["selected"], json!("syslogd"));
    assert!(!app.active_page_dirty());

    // Enter on a selected table row opens the Markdown info overlay.
    press(&mut app, KeyCode::Enter);
    match app.overlay() {
        Some(Overlay::Result { format, body, .. }) => {
            assert_eq!(*format, crate::view::ResultFormat::Markdown);
            assert!(body.contains("# syslogd"), "{body}");
            assert!(body.contains("Do we need it?"), "{body}");
        }
        other => panic!(
            "expected markdown result overlay, got {}",
            overlay_name(other)
        ),
    }
    press(&mut app, KeyCode::PageDown);
    match app.overlay() {
        Some(Overlay::Result { scroll, .. }) => assert!(*scroll > 0),
        other => panic!("expected result overlay, got {}", overlay_name(other)),
    }
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay().is_none());

    // Immediate action plans, applies and reloads without a blocking transaction popup.
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Action("info".to_owned()))
    );
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Action("start".to_owned()))
    );
    let before_apply = fixture
        .log_entries()
        .iter()
        .filter(|entry| entry.as_str() == "apply:fixture")
        .count();
    press(&mut app, KeyCode::Enter);
    assert!(
        app.overlay().is_none(),
        "immediate action keeps page visible"
    );
    assert!(fixture.persistent()["running"].as_bool().unwrap_or(false));
    let after_apply = fixture
        .log_entries()
        .iter()
        .filter(|entry| entry.as_str() == "apply:fixture")
        .count();
    assert_eq!(after_apply, before_apply + 1);
    assert_eq!(page(&app).view_result.state["running"], json!(true));
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Action("start".to_owned()))
    );
    assert!(!app.active_page_dirty());
}

#[test]
fn info_action_node_opens_markdown_overlay() {
    let (mut app, _fixture, _root) = services_like_fixture("app-services-info-action");
    app.open_page("fixture", "services").expect("services page");
    while page(&app).focusables.get(page(&app).focus) != Some(&FocusItem::Action("info".to_owned()))
    {
        press(&mut app, KeyCode::Tab);
    }
    press(&mut app, KeyCode::Enter);
    match app.overlay() {
        Some(Overlay::Result { format, body, .. }) => {
            assert_eq!(*format, crate::view::ResultFormat::Markdown);
            assert!(body.contains("# logd"), "{body}");
        }
        other => panic!(
            "expected markdown result overlay, got {}",
            overlay_name(other)
        ),
    }
}

fn cell_col(row: &str, needle: &str) -> u16 {
    let start = row.find(needle).expect("needle in row");
    row[..start].chars().count() as u16
}

#[test]
fn services_table_rows_are_compact_and_carry_neon_tones() {
    let (mut app, _fixture, _root) = services_like_fixture("app-services-render");
    app.open_page("fixture", "services").expect("services page");
    let width = 100;
    let height = 32;
    let theme = *app.theme();
    let buf = crate::render::render_buffer(&mut app, width, height);
    let rows =
        crate::test_support::buffer_rows(&buf, ratatui::layout::Rect::new(0, 0, width, height));
    let filter_row = rows
        .iter()
        .find(|row| row.contains("Filter") && row.contains("running"))
        .expect("filter row shows all choices");
    for option in ["all", "running", "stopped", "enabled", "disabled"] {
        assert!(
            filter_row.contains(option),
            "missing filter `{option}` in {filter_row:?}"
        );
    }
    let logd_y = rows
        .iter()
        .position(|row| row.contains("logd") && row.contains("stopped"))
        .expect("logd row");
    let syslogd_y = rows
        .iter()
        .position(|row| row.contains("syslogd") && row.contains("failed"))
        .expect("syslogd row");
    assert_eq!(
        syslogd_y,
        logd_y + 1,
        "service rows must be contiguous without blank lines:\n{}",
        rows.join("\n")
    );
    let header_y = rows
        .iter()
        .position(|row| row.contains("Service") && row.contains("Restarts"))
        .or_else(|| {
            rows.iter()
                .position(|row| row.contains("Service") && row.contains("Enabled"))
        })
        .expect("table header");
    assert_eq!(logd_y, header_y + 1, "header and first row are contiguous");

    let logd_row = &rows[logd_y];
    let stopped = buf
        .cell((cell_col(logd_row, "stopped"), logd_y as u16))
        .expect("stopped cell");
    assert_eq!(stopped.fg, theme.semantic_color("accent"));
    let enabled = buf
        .cell((cell_col(logd_row, "enabled"), logd_y as u16))
        .expect("enabled cell");
    assert_eq!(enabled.fg, theme.semantic_color("success"));
    assert_eq!(
        buf.cell((cell_col(logd_row, "stopped"), logd_y as u16))
            .expect("selected row")
            .bg,
        theme.selected,
        "selected row keeps its highlight"
    );
    let syslogd_row = &rows[syslogd_y];
    let failed = buf
        .cell((cell_col(syslogd_row, "failed"), syslogd_y as u16))
        .expect("failed cell");
    assert_eq!(failed.fg, theme.semantic_color("error"));

    // Selecting the table and opening info renders Markdown on a darker panel without
    // blacking out the page behind it.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    let overlay_buf = crate::render::render_buffer(&mut app, width, 30);
    let dark = theme.overlay_surface();
    assert_ne!(dark, theme.surface, "overlay panel is visibly darker");
    assert_eq!(
        overlay_buf.cell((0, 1)).expect("page corner").bg,
        buf.cell((0, 1)).expect("original page corner").bg,
        "markdown popup leaves the page visible behind it"
    );
    let dark_cells = overlay_buf
        .content
        .iter()
        .filter(|cell| cell.bg == dark)
        .count();
    assert!(dark_cells > 0, "markdown panel uses the darker surface");
    assert!(
        dark_cells < overlay_buf.content.len(),
        "markdown panel must not black out the whole screen"
    );
    let overlay_text =
        crate::test_support::buffer_text(&overlay_buf, ratatui::layout::Rect::new(0, 0, width, 30));
    for needle in [
        "What is this service doing?",
        "What it does:",
        "Do we need it?",
        "Required at boot:",
    ] {
        assert!(
            overlay_text.contains(needle),
            "missing `{needle}` in:\n{overlay_text}"
        );
    }
    let title_row =
        crate::test_support::buffer_rows(&overlay_buf, ratatui::layout::Rect::new(0, 0, width, 30))
            .into_iter()
            .find(|row| row.contains("What is this service doing?"))
            .expect("markdown heading row");
    assert!(
        title_row.contains("What is this service doing?"),
        "{title_row}"
    );
}

#[test]
fn selectable_table_auto_scrolls_to_keep_the_selected_row_visible() {
    let schema = json!({"type":"object","properties":{"selected":{"type":"string"}}});
    let capabilities = vec![
        query_capability("fixture.status", json!({"type":"object","properties":{}})),
        mutation_capability(
            "fixture.select",
            schema,
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        ),
    ];
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Dense",
        10,
        &[("rows", "Rows", 10)],
        capabilities,
        json!({"selected":"row-00"}),
        |draft, _page| {
            let selected = draft["selected"].as_str().unwrap_or("row-00");
            let mut rows = vec![json!(["Service", "State"])];
            for index in 0..40 {
                let name = format!("row-{index:02}");
                rows.push(json!([
                    {"text":name,"tone":"accent"},
                    {"text":if index == 0 {"stopped"} else {"running"},"tone":if index == 0 {"accent"} else {"success"}}
                ]));
            }
            let mut table = node(
                "table",
                ViewNodeKind::Table,
                "Rows",
                serde_json::Value::Array(rows),
            );
            table.extensions.insert(
                crate::view::SELECTION_EXTENSION.to_owned(),
                json!({
                    "capability":"fixture.select",
                    "argument":"selected",
                    "key_column":0,
                    "selected":selected,
                    "ephemeral":true
                }),
            );
            table
                .extensions
                .insert(crate::view::SPACING_EXTENSION.to_owned(), json!("compact"));
            simple_view("Rows", vec![table])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-selection-scroll");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "rows").expect("rows page");
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Selection("table".to_owned()))
    );
    for _ in 0..25 {
        press(&mut app, KeyCode::Down);
    }
    let table = super::find_node(&page(&app).view, "table").expect("table");
    let selection = table
        .extensions
        .get(crate::view::SELECTION_EXTENSION)
        .expect("selection");
    assert_eq!(selection["selected"], json!("row-25"));
    let width = 100;
    let height = 24;
    let buf = crate::render::render_buffer(&mut app, width, height);
    let rows =
        crate::test_support::buffer_rows(&buf, ratatui::layout::Rect::new(0, 0, width, height));
    assert!(
        rows.iter().any(|row| row.contains("row-25")),
        "selected row auto-scrolls into view:\n{}",
        rows.join("\n")
    );
    assert!(page(&app).scroll > 0, "page scroll follows the selection");
}

fn ability_checkbox_fixture(name: &str) -> (App, FixtureModule, std::path::PathBuf) {
    let capabilities = vec![
        query_capability("fixture.status", json!({"type":"object","properties":{}})),
        query_capability(
            "fixture.describe",
            json!({"type":"object","properties":{"name":{"type":"string"}}}),
        ),
        mutation_capability(
            "fixture.toggle",
            json!({"type":"object","properties":{
                "name":{"type":"string"},"field":{"type":"string"},"value":{"type":"boolean"}
            }}),
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        ),
    ];
    let initial = json!({"selected":"logd","pending":{}});
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Services",
        10,
        &[("services", "Services", 10)],
        capabilities,
        initial,
        |draft, _page| {
            let pending = draft.get("pending");
            let selected = draft["selected"].as_str().unwrap_or("logd");
            let checked_for = |service: &str, field: &str, live: bool| -> bool {
                pending
                    .and_then(|pending| pending.get(service))
                    .and_then(|entry| entry.get(field))
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(live)
            };
            let rows = json!([
                ["Service", "State", "Enabled", "Restarts"],
                [
                    {"text":"logd","tone":"accent"},
                    {"text":"running","checked":checked_for("logd","state",true),"tone":"success"},
                    {"text":"enabled","checked":checked_for("logd","enabled",true),"tone":"success"},
                    "1"
                ],
                [
                    {"text":"syslogd","tone":"accent"},
                    {"text":"stopped","checked":checked_for("syslogd","state",false),"tone":"error"},
                    {"text":"disabled","checked":checked_for("syslogd","enabled",false),"tone":"error"},
                    "0"
                ]
            ]);
            let mut table = node("table", ViewNodeKind::Table, "Table", rows);
            table.extensions.insert(
                crate::view::SELECTION_EXTENSION.to_owned(),
                json!({
                    "capability":"fixture.select","argument":"selected","key_column":0,
                    "selected":selected,"info_capability":"fixture.describe",
                    "info_argument":"name","info_format":"markdown","ephemeral":true
                }),
            );
            table.extensions.insert(
                crate::view::ABILITIES_EXTENSION.to_owned(),
                json!({
                    "version":1,"kind":"checkbox-table",
                    "row_key":{"column":0,"argument":"name"},"selected":selected,
                    "columns":[
                        {"id":"service","label":"Service","kind":"text","focusable":false},
                        {"id":"state","label":"State","kind":"checkbox","focusable":true,
                         "on_tone":"success","off_tone":"error",
                         "toggle":{"capability":"fixture.toggle","arguments":{"name":"@row.key","field":"state","value":"@toggled"}}},
                        {"id":"enabled","label":"Enabled","kind":"checkbox","focusable":true,
                         "on_tone":"success","off_tone":"error",
                         "toggle":{"capability":"fixture.toggle","arguments":{"name":"@row.key","field":"enabled","value":"@toggled"}}},
                        {"id":"restarts","label":"Restarts","kind":"text","focusable":false}
                    ],
                    "keys":{"row_previous":"up","row_next":"down","column_previous":"left","column_next":"right","toggle":"space","inspect":"enter"},
                    "inspect":{"capability":"fixture.describe","argument":"name","format":"markdown"},
                    "apply":{"label":"Apply"},"discard":{"label":"Discard"}
                }),
            );
            let mut filter = node("filter", ViewNodeKind::Choice, "Filter", json!("all"));
            filter.extensions.insert(
                crate::view::OPTIONS_EXTENSION.to_owned(),
                json!(["all", "running", "stopped"]),
            );
            filter.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability":"fixture.set","argument":"filter"}),
            );
            let mut apply = node("apply", ViewNodeKind::Action, "Apply", json!(null));
            apply
                .extensions
                .insert(crate::view::APPLY_ACTION_EXTENSION.to_owned(), json!(true));
            View {
                title: Some("Services".to_owned()),
                nodes: vec![filter, table, apply],
            }
        },
    );
    let (mut plane, caller, root, _theme) = control_plane(name);
    fixture.install(&mut plane);
    let app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    (app, fixture, root)
}

#[test]
fn checkbox_table_abilities_render_and_apply_discard_locally() {
    let (mut app, fixture, _root) = ability_checkbox_fixture("app-abilities");
    app.open_page("fixture", "services").expect("page");
    let theme = *app.theme();
    let width = 100;
    let height = 26;
    let buf = crate::render::render_buffer(&mut app, width, height);
    let rows =
        crate::test_support::buffer_rows(&buf, ratatui::layout::Rect::new(0, 0, width, height));
    let logd_y = rows
        .iter()
        .position(|row| row.contains("logd"))
        .expect("logd row");
    let syslogd_y = rows
        .iter()
        .position(|row| row.contains("syslogd"))
        .expect("syslogd row");
    let logd_row = &rows[logd_y];
    let check_x = cell_col(logd_row, "☑") as usize;
    assert_eq!(
        buf.cell((check_x as u16, logd_y as u16))
            .expect("checked")
            .fg,
        theme.semantic_color("success")
    );
    let syslogd_row = &rows[syslogd_y];
    let unchecked_x = syslogd_row
        .chars()
        .position(|c| c == '☐')
        .expect("unchecked");
    assert_eq!(
        buf.cell((unchecked_x as u16, syslogd_y as u16))
            .expect("unchecked")
            .fg,
        theme.semantic_color("error")
    );

    // Focus the table, move down locally, move to Enabled, then toggle Space.
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Selection("table".to_owned()))
    );
    press(&mut app, KeyCode::Down);
    assert!(
        !fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.select")
    );
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Char(' '));
    assert!(
        !fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.toggle"),
        "checkbox toggle is staged locally until Apply"
    );
    assert!(
        app.active_page_dirty(),
        "pending checkbox change marks page dirty"
    );

    // Discard restores the baseline; then toggle again and use Apply.
    while page(&app).focusables.get(page(&app).focus) != Some(&FocusItem::Discard) {
        press(&mut app, KeyCode::Tab);
    }
    press(&mut app, KeyCode::Enter);
    assert!(!app.active_page_dirty());
    while page(&app).focusables.get(page(&app).focus)
        != Some(&FocusItem::Selection("table".to_owned()))
    {
        press(&mut app, KeyCode::Tab);
    }
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Char(' '));
    assert!(app.active_page_dirty());
    while page(&app).focusables.get(page(&app).focus)
        != Some(&FocusItem::Action("apply".to_owned()))
    {
        press(&mut app, KeyCode::Tab);
    }
    press(&mut app, KeyCode::Enter);
    assert!(!app.active_page_dirty(), "Apply clears pending changes");
    assert!(
        fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.toggle")
    );
    assert!(
        fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "apply:fixture")
    );
    assert!(
        page(&app)
            .focusables
            .iter()
            .all(|item| !matches!(item, FocusItem::Action(id) if id == "start" || id == "stop"))
    );
}

fn dense_navigation_app(name: &str) -> App {
    let pages: Vec<(String, String, i32)> = (1..=40)
        .map(|index| (format!("p{index}"), format!("Page {index}"), index))
        .collect();
    let page_refs: Vec<(&str, &str, i32)> = pages
        .iter()
        .map(|(id, title, order)| (id.as_str(), title.as_str(), *order))
        .collect();
    let fixture = FixtureModule::new(
        "dense",
        "dense",
        "Dense",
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
    let (mut plane, caller, _root, _theme) = control_plane(name);
    fixture.install(&mut plane);
    App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    )
}

#[test]
fn browser_navigation_wraps_at_both_ends_and_scrolls_to_selection() {
    let mut app = dense_navigation_app("app-nav-wrap");
    let rows = app.navigation().rows().len();
    assert!(rows > 10);
    app.set_nav_viewport_height(5);
    assert_eq!((app.nav_cursor, app.nav_scroll), (0, 0));

    press(&mut app, KeyCode::Up);
    assert_eq!(app.nav_cursor, rows - 1, "Up at top jumps to last row");
    assert_eq!(app.nav_scroll, rows - 5, "bottom row scrolls into view");

    press(&mut app, KeyCode::Down);
    assert_eq!(app.nav_cursor, 0, "Down at bottom jumps to first row");
    assert_eq!(app.nav_scroll, 0, "first row scrolls back to top");

    press(&mut app, KeyCode::Char('k'));
    assert_eq!(app.nav_cursor, rows - 1, "k wraps like Up");
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(app.nav_cursor, 0, "j wraps like Down");

    for _ in 0..rows {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.nav_cursor, 0, "a full Down cycle returns to row zero");
    assert_eq!(app.nav_scroll, 0);
}

#[test]
fn browser_page_keys_jump_viewport_and_clamp_at_ends() {
    let mut app = dense_navigation_app("app-nav-paging");
    let rows = app.navigation().rows().len();
    app.set_nav_viewport_height(5);

    press(&mut app, KeyCode::PageUp);
    assert_eq!(
        (app.nav_cursor, app.nav_scroll),
        (0, 0),
        "PageUp clamps at top"
    );

    press(&mut app, KeyCode::PageDown);
    assert_eq!((app.nav_cursor, app.nav_scroll), (5, 5));
    press(&mut app, KeyCode::PageDown);
    assert_eq!((app.nav_cursor, app.nav_scroll), (10, 10));
    press(&mut app, KeyCode::PageUp);
    assert_eq!((app.nav_cursor, app.nav_scroll), (5, 5));

    for _ in 0..20 {
        press(&mut app, KeyCode::PageDown);
    }
    assert_eq!(app.nav_cursor, rows - 1);
    assert_eq!(app.nav_scroll, rows - 5);

    press(&mut app, KeyCode::PageDown);
    assert_eq!(
        (app.nav_cursor, app.nav_scroll),
        (rows - 1, rows - 5),
        "PageDown clamps at the last row"
    );

    press(&mut app, KeyCode::PageUp);
    assert_eq!(app.nav_cursor, rows - 6);
    assert_eq!(app.nav_scroll, rows - 10);
}

#[test]
fn table_selection_enter_commits_select_capability_without_info_query() {
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        vec![mutation_capability(
            "fixture.select",
            json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"]
            }),
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        )],
        json!({"name": "alpha"}),
        |draft, _page| {
            let selected = draft
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("alpha")
                .to_owned();
            let mut table = node(
                "fixture_table",
                ViewNodeKind::Table,
                "Accounts",
                json!([["User"], ["alpha"], ["beta"]]),
            );
            table.help = Some("Enter loads the selected account".to_owned());
            table.extensions.insert(
                SELECTION_EXTENSION.to_owned(),
                json!({
                    "capability": "fixture.select",
                    "argument": "name",
                    "key_column": 0,
                    "selected": selected,
                    "ephemeral": true
                }),
            );
            let readout = node(
                "fixture_readout",
                ViewNodeKind::ReadOnly,
                "Selected",
                json!(selected),
            );
            simple_view("Main", vec![table, readout])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-selection-commit");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("open page");
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Selection("fixture_table".to_owned()))
    );
    let buf = crate::render::render_buffer(&mut app, 100, 26);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 26));
    assert!(
        text.contains("Enter loads the selected account"),
        "table hint must be visible: {text}"
    );

    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(
        app.overlay().is_none(),
        "selection is an ephemeral mutation"
    );
    assert_eq!(page(&app).view_result.state["name"], "beta");
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Selection("fixture_table".to_owned())),
        "focus stays on the table after selection reload"
    );
    assert!(
        fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.select"),
        "selection binding invoked its capability: {:?}",
        fixture.log_entries()
    );
}

#[test]
fn vertical_sliders_resize_and_keep_edits_across_tabs() {
    use raven_setup::sdk::view::{SLIDER_EXTENSION, SLIDER_FEATURE, VERTICAL_SLIDERS_EXTENSION};
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities(
            "fixture",
            false,
            json!({"type":"object","properties":{
            "tab":{"type":"string"},"first":{"type":"integer"},"second":{"type":"integer"}}}),
        ),
        json!({"tab":"Levels","first":0,"second":0}),
        |draft, _| {
            let mut tabs = node("tabs", ViewNodeKind::Choice, "Tabs", draft["tab"].clone());
            tabs.extensions.insert(TABS_EXTENSION.into(), json!(true));
            tabs.extensions
                .insert(OPTIONS_EXTENSION.into(), json!(["Levels", "Other"]));
            tabs.extensions.insert(
                BINDING_EXTENSION.into(),
                json!({"capability":"fixture.set","argument":"tab"}),
            );
            let mut nodes = vec![tabs];
            if draft["tab"] == "Levels" {
                let mut bank =
                    raven_setup::sdk::view::view_node("bank", ViewNodeKind::Form).unwrap();
                bank.extensions.insert(
                    VERTICAL_SLIDERS_EXTENSION.into(),
                    json!({"unit":"dB","bottom_margin":1}),
                );
                for id in ["first", "second"] {
                    let mut field = node(id, ViewNodeKind::Numeric, id, draft[id].clone());
                    field.required = Some(vec![SLIDER_FEATURE.into()]);
                    field.extensions.insert(
                        SLIDER_EXTENSION.into(),
                        json!({"min":-12,"max":12,"step":1,"vertical":true}),
                    );
                    field.extensions.insert(
                        BINDING_EXTENSION.into(),
                        json!({"capability":"fixture.set","argument":id}),
                    );
                    bank.children.push(field);
                }
                nodes.push(bank);
            }
            nodes.push(raven_setup::sdk::view::apply_node("save", "Apply").unwrap());
            simple_view("Main", nodes)
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("vertical-sliders");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").unwrap();
    for (width, height) in [(80, 24), (102, 30), (132, 44)] {
        let buf = crate::render::render_buffer(&mut app, width, height);
        let rows = buffer_rows(&buf, buf.area);
        for text in ["+12", "-12", "dB", "first", "second", "Apply", "Discard"] {
            assert!(
                rows.iter().any(|r| r.contains(text)),
                "missing {text}: {rows:?}"
            );
        }
        let bottom = rows.iter().position(|r| r.contains("second")).unwrap();
        assert!(bottom >= height as usize - 7);
    }
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char(']'));
    assert!(app.active_page_dirty());
    press(&mut app, KeyCode::Char('['));
    assert_eq!(page(&app).fields["first"].control.text(), "-1");
    assert_eq!(page(&app).fields["second"].control.text(), "1");
    app.discard_active_page();
    assert_eq!(page(&app).fields["first"].control.text(), "0");
    assert!(!app.active_page_dirty());
}

#[test]
fn tabs_widget_switches_tab_ephemerally_and_table_fills_page() {
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        vec![mutation_capability(
            "fixture.tab",
            json!({
                "type": "object",
                "properties": {"tab": {"type": "string", "enum": ["Users", "Groups"]}},
                "required": ["tab"]
            }),
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        )],
        json!({"tab": "Users"}),
        |draft, _page| {
            let tab = draft
                .get("tab")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Users")
                .to_owned();
            let mut tabs = node("tabs", ViewNodeKind::Choice, "Tabs", json!(tab));
            tabs.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability": "fixture.tab", "argument": "tab"}),
            );
            tabs.extensions
                .insert(OPTIONS_EXTENSION.to_owned(), json!(["Users", "Groups"]));
            tabs.extensions
                .insert(EPHEMERAL_EXTENSION.to_owned(), json!(true));
            tabs.extensions
                .insert(TABS_EXTENSION.to_owned(), json!(true));
            let mut table = node(
                "content_table",
                ViewNodeKind::Table,
                "",
                json!([["Column"], [tab.clone()], ["second row"]]),
            );
            table.extensions.insert(
                SELECTION_EXTENSION.to_owned(),
                json!({"argument": "name", "key_column": 0, "selected": tab, "ephemeral": true}),
            );
            table
                .extensions
                .insert(TABLE_FILL_EXTENSION.to_owned(), json!(true));
            table.help = Some("Table hint sits above one blank line".to_owned());
            let note = node("note", ViewNodeKind::Text, "Note", json!(""));
            simple_view("Main", vec![tabs, table, note])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-tabs");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("open page");
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Selection("content_table".to_owned())),
        "tabs are display-only; focus starts on the table"
    );
    assert!(
        !page(&app).focusables.contains(&FocusItem::Discard),
        "full-page table page has no bottom discard bar"
    );
    let buf = crate::render::render_buffer(&mut app, 100, 26);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 26));
    assert!(text.contains("Users") && text.contains("Groups"), "{text}");
    assert!(
        text.contains("╭") && text.contains("╰"),
        "classic tabs: {text}"
    );
    assert!(!text.contains("Discard"), "{text}");
    let rows = crate::test_support::buffer_rows(&buf, ratatui::layout::Rect::new(0, 0, 100, 26));
    let content = |row: &str| row.chars().skip(28).collect::<String>();
    assert!(
        content(&rows[23]).contains("Table hint sits above one blank line"),
        "hint should be pinned at the bottom of the table: {rows:#?}"
    );
    assert!(
        content(&rows[24]).trim().is_empty(),
        "one empty line must separate the hint from the bottom/footer: {rows:#?}"
    );

    // ] switches tab while the table has focus and preserves table focus.
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(page(&app).view_result.state["tab"], "Groups");
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Selection("content_table".to_owned()))
    );
    press(&mut app, KeyCode::Char('['));
    assert_eq!(page(&app).view_result.state["tab"], "Users");

    // Tab only moves focus; it never switches the tab or changes tab styling.
    press(&mut app, KeyCode::Tab);
    assert_eq!(page(&app).view_result.state["tab"], "Users");
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Field("note".to_owned()))
    );

    // Brackets edit text when a text field is focused.
    press(&mut app, KeyCode::Char('['));
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(page(&app).view_result.state["tab"], "Users");
    assert_eq!(page(&app).fields["note"].control.text(), "[]");

    // Tab from the text field wraps back to the table; brackets still switch tabs there.
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Selection("content_table".to_owned()))
    );
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(page(&app).view_result.state["tab"], "Groups");
}
#[test]
fn modal_dialog_traps_focus_and_escape_cancels_without_flushing() {
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        vec![
            mutation_capability(
                "fixture.open",
                json!({"type": "object", "properties": {"name": {"type": "string"}}}),
                false,
                raven_setup::transaction::TransactionSemantics::Compensating,
            ),
            mutation_capability(
                "fixture.configure",
                json!({
                    "type": "object",
                    "properties": {"name": {"type": "string"}},
                    "additionalProperties": false
                }),
                false,
                raven_setup::transaction::TransactionSemantics::Compensating,
            ),
            mutation_capability(
                "fixture.cancel",
                json!({"type": "object", "properties": {"cancel": {"type": "boolean"}}}),
                false,
                raven_setup::transaction::TransactionSemantics::Compensating,
            ),
        ],
        json!({}),
        |draft, _page| {
            let mut nodes = Vec::new();
            let mut table = node(
                "table",
                ViewNodeKind::Table,
                "Accounts",
                json!([["User"], ["alpha"], ["beta"]]),
            );
            table.extensions.insert(
                SELECTION_EXTENSION.to_owned(),
                json!({
                    "capability": "fixture.open",
                    "argument": "name",
                    "key_column": 0,
                    "selected": "alpha",
                    "ephemeral": true
                }),
            );
            nodes.push(table);
            let opened = draft.get("name").is_some();
            let cancelled = draft.get("cancel").is_some();
            if opened && !cancelled {
                let mut field = node("dialog_field", ViewNodeKind::Text, "Name", json!(""));
                field.extensions.insert(
                    BINDING_EXTENSION.to_owned(),
                    json!({"capability": "fixture.configure", "argument": "name"}),
                );
                let mut cancel = node("dialog_cancel", ViewNodeKind::Action, "Cancel", json!(null));
                cancel.action = Some(raven_setup::session::ActionBinding {
                    capability: "fixture.cancel".to_owned(),
                    arguments: Some(json!({"cancel": true})),
                });
                cancel
                    .extensions
                    .insert(DIALOG_CANCEL_EXTENSION.to_owned(), json!(true));
                let mut dialog = node("dialog", ViewNodeKind::Dialogs, "", json!(null));
                dialog.title = Some("Edit row".to_owned());
                dialog.children = vec![field, cancel];
                nodes.push(dialog);
            }
            simple_view("Main", nodes)
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-dialog");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("open page");
    press(&mut app, KeyCode::Enter);
    assert!(
        page(&app)
            .focusables
            .contains(&FocusItem::Field("dialog_field".to_owned()))
    );
    assert!(
        page(&app)
            .focusables
            .contains(&FocusItem::Action("dialog_cancel".to_owned()))
    );
    assert!(
        !page(&app)
            .focusables
            .iter()
            .any(|item| matches!(item, FocusItem::Selection(id) if id == "table")),
        "background table is not focusable while dialog is open"
    );
    assert!(
        !page(&app).focusables.contains(&FocusItem::Discard),
        "dialog replaces page discard"
    );
    let buf = crate::render::render_buffer(&mut app, 100, 28);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 28));
    assert!(text.contains("Edit row") && text.contains("Name"), "{text}");
    assert!(text.contains("Cancel"), "{text}");

    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay().is_none(), "Esc is not an error dialog");
    assert_eq!(page(&app).view_result.state["cancel"], true);
    assert!(
        !fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.configure"),
        "cancelling the dialog must not flush local field edits: {:?}",
        fixture.log_entries()
    );
    assert!(
        page(&app)
            .focusables
            .iter()
            .any(|item| matches!(item, FocusItem::Selection(id) if id == "table")),
        "dialog cancel returns to the table"
    );
}

#[test]
fn live_options_update_the_selected_label_without_committing_local_edits() {
    use raven_setup::sdk::view::{
        CHOICE_LIST_EXTENSION, CHOICE_LIST_FEATURE, LIVE_OPTIONS_EXTENSION,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let online = Arc::new(AtomicBool::new(true));
    let source = online.clone();
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities(
            "fixture",
            false,
            json!({"type":"object","properties":{"preset":{"type":"string"}}}),
        ),
        json!({"preset":"A"}),
        move |_, _| {
            let label = if source.load(Ordering::Relaxed) {
                "A"
            } else {
                "Offline"
            };
            let mut list = node("preset", ViewNodeKind::Choice, "Preset", json!(label));
            list.required = Some(vec![CHOICE_LIST_FEATURE.into()]);
            list.extensions
                .insert(OPTIONS_EXTENSION.into(), json!(["Other", label]));
            list.extensions
                .insert(CHOICE_LIST_EXTENSION.into(), json!(true));
            list.extensions
                .insert(LIVE_OPTIONS_EXTENSION.into(), json!(true));
            list.extensions.insert(
                BINDING_EXTENSION.into(),
                json!({"capability":"fixture.set","argument":"preset"}),
            );
            simple_view(
                "Main",
                vec![list, node("size", ViewNodeKind::Numeric, "Size", json!(10))],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("live-options");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").unwrap();
    online.store(false, Ordering::Relaxed);
    assert!(app.tick());
    assert_eq!(page(&app).fields["preset"].control.text(), "Offline");
    assert!(!app.active_page_dirty());
    page_mut(&mut app)
        .fields
        .get_mut("size")
        .unwrap()
        .control
        .set_text("42");
    online.store(true, Ordering::Relaxed);
    page_mut(&mut app).last_caption_poll = None;
    assert!(app.tick());
    assert_eq!(page(&app).fields["preset"].control.text(), "A");
    assert_eq!(page(&app).fields["size"].control.text(), "42");
    assert!(app.active_page_dirty());
    assert_eq!(fixture.call_count("invoke"), 0);
    assert_eq!(fixture.call_count("apply"), 0);
}

#[test]
fn live_list_refreshes_dependent_fields_without_applying() {
    use raven_setup::sdk::view::{
        CHOICE_LIST_EXTENSION, CHOICE_LIST_FEATURE, PREVIEW_EXTENSION, PREVIEW_FEATURE,
    };
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities(
            "fixture",
            false,
            json!({"type":"object","properties":{"preset":{"type":"string"}}}),
        ),
        json!({"preset":"Small"}),
        |draft, _| {
            let mut list = node(
                "preset",
                ViewNodeKind::Choice,
                "Preset",
                draft["preset"].clone(),
            );
            list.required = Some(vec![CHOICE_LIST_FEATURE.into(), PREVIEW_FEATURE.into()]);
            list.extensions
                .insert(OPTIONS_EXTENSION.into(), json!(["Small", "Large"]));
            list.extensions
                .insert(CHOICE_LIST_EXTENSION.into(), json!(true));
            list.extensions
                .insert(PREVIEW_EXTENSION.into(), json!(true));
            list.extensions.insert(
                BINDING_EXTENSION.into(),
                json!({"capability":"fixture.set","argument":"preset"}),
            );
            let size = if draft["preset"] == "Small" { 10 } else { 20 };
            simple_view(
                "Main",
                vec![
                    list,
                    node("size", ViewNodeKind::Numeric, "Size", json!(size)),
                ],
            )
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("preview-list");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").unwrap();
    press(&mut app, KeyCode::Down);
    assert_eq!(fixture.call_count("preview"), 1);
    assert_eq!(fixture.call_count("apply"), 0);
    assert_eq!(page(&app).fields["size"].control.text(), "20");
    assert!(app.active_page_dirty());
    app.discard_active_page();
    assert_eq!(page(&app).fields["size"].control.text(), "10");
    assert_eq!(fixture.call_count("release"), 1);
}

#[test]
fn dropdown_previews_only_confirmed_changes_until_discard() {
    use raven_setup::sdk::view::{PREVIEW_EXTENSION, PREVIEW_FEATURE};
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        fixture_capabilities(
            "fixture",
            false,
            json!({"type":"object","properties":{"size":{"type":"string"}}}),
        ),
        json!({"size":"Small"}),
        |draft, _| {
            let mut field = node("size", ViewNodeKind::Choice, "Size", draft["size"].clone());
            field.required = Some(vec![PREVIEW_FEATURE.into()]);
            field
                .extensions
                .insert(OPTIONS_EXTENSION.into(), json!(["Small", "Large"]));
            field
                .extensions
                .insert(DROPDOWN_EXTENSION.into(), json!(true));
            field
                .extensions
                .insert(PREVIEW_EXTENSION.into(), json!(true));
            field.extensions.insert(
                BINDING_EXTENSION.into(),
                json!({"capability":"fixture.set","argument":"size"}),
            );
            simple_view("Main", vec![field])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("preview-dropdown");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").unwrap();
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    assert_eq!(fixture.call_count("preview"), 0);
    press(&mut app, KeyCode::Enter);
    assert_eq!(fixture.call_count("preview"), 1);
    assert_eq!(fixture.call_count("apply"), 0);
    assert_eq!(page(&app).fields["size"].control.text(), "Large");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(fixture.call_count("release"), 1);
    assert_eq!(page(&app).fields["size"].control.text(), "Small");
}

#[test]
fn dropdown_field_opens_selects_and_commits_ephemerally() {
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        vec![mutation_capability(
            "fixture.set",
            json!({
                "type": "object",
                "properties": {"size": {"type": "string"}},
                "additionalProperties": false
            }),
            false,
            raven_setup::transaction::TransactionSemantics::Compensating,
        )],
        json!({"size": "5 MB"}),
        |draft, _page| {
            let value = draft
                .get("size")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("5 MB");
            let mut dropdown = node("size", ViewNodeKind::Choice, "Rotate after", json!(value));
            dropdown.extensions.insert(
                OPTIONS_EXTENSION.to_owned(),
                json!(["1 MB", "5 MB", "Custom..."]),
            );
            dropdown
                .extensions
                .insert(DROPDOWN_EXTENSION.to_owned(), json!(true));
            dropdown.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({"capability": "fixture.set", "argument": "size"}),
            );
            dropdown
                .extensions
                .insert(EPHEMERAL_EXTENSION.to_owned(), json!(true));
            simple_view("Main", vec![dropdown])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-dropdown");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("open page");
    assert_eq!(
        page(&app).focusables.first(),
        Some(&FocusItem::Field("size".to_owned()))
    );
    let buf = crate::render::render_buffer(&mut app, 100, 24);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 24));
    assert!(text.contains("5 MB"), "{text}");

    press(&mut app, KeyCode::Enter);
    assert!(page(&app).fields["size"].control.dropdown_open());
    press(&mut app, KeyCode::Down);
    let buf = crate::render::render_buffer(&mut app, 100, 24);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 24));
    assert!(text.contains("Custom..."), "{text}");
    press(&mut app, KeyCode::Enter);
    assert!(!page(&app).fields["size"].control.dropdown_open());
    assert_eq!(page(&app).view_result.state["size"], json!("Custom..."));
    assert!(fixture.call_count("invoke") > 0);

    press(&mut app, KeyCode::Enter);
    assert!(page(&app).fields["size"].control.dropdown_open());
    press(&mut app, KeyCode::Esc);
    assert!(!page(&app).fields["size"].control.dropdown_open());
    assert!(matches!(app.screen, Screen::Page(_)));
}

#[test]
fn inline_add_button_and_delete_key_dispatch_selected_row() {
    let fixture = FixtureModule::new(
        "fixture",
        "system",
        "System",
        "Fixture",
        10,
        &[("main", "Main", 10)],
        vec![
            mutation_capability(
                "fixture.add",
                json!({"type": "object", "properties": {}}),
                false,
                raven_setup::transaction::TransactionSemantics::Compensating,
            ),
            mutation_capability(
                "fixture.delete",
                json!({
                    "type": "object",
                    "properties": {"name": {"type": "string"}},
                    "required": ["name"]
                }),
                false,
                raven_setup::transaction::TransactionSemantics::Compensating,
            ),
        ],
        json!({}),
        |_draft, _page| {
            let mut add = node("add_button", ViewNodeKind::Action, "Add group", json!(null));
            add.action = Some(raven_setup::session::ActionBinding {
                capability: "fixture.add".to_owned(),
                arguments: Some(json!({})),
            });
            add.extensions
                .insert(INLINE_ACTION_EXTENSION.to_owned(), json!(true));
            let mut toggle = node(
                "toggle_button",
                ViewNodeKind::Action,
                "Enabled",
                json!(null),
            );
            toggle.action = Some(raven_setup::session::ActionBinding {
                capability: "fixture.add".to_owned(),
                arguments: Some(json!({})),
            });
            toggle
                .extensions
                .insert(INLINE_ACTION_EXTENSION.to_owned(), json!(true));
            let mut table = node(
                "groups_table",
                ViewNodeKind::Table,
                "",
                json!([["Group"], ["alpha"], ["beta"]]),
            );
            table.extensions.insert(
                SELECTION_EXTENSION.to_owned(),
                json!({
                    "argument": "name",
                    "key_column": 0,
                    "selected": "alpha",
                    "ephemeral": true
                }),
            );
            table.extensions.insert(
                DELETE_EXTENSION.to_owned(),
                json!({"capability": "fixture.delete", "argument": "name"}),
            );
            simple_view("Main", vec![add, toggle, table])
        },
    );
    let (mut plane, caller, _root, _theme) = control_plane("app-inline-delete");
    fixture.install(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("fixture", "main").expect("open page");
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Action("add_button".to_owned()))
    );
    let buf = crate::render::render_buffer(&mut app, 100, 26);
    let text = buffer_text(&buf, ratatui::layout::Rect::new(0, 0, 100, 26));
    assert!(text.contains("Add group"), "{text}");
    let rows = buffer_rows(&buf, ratatui::layout::Rect::new(0, 0, 100, 26));
    let bar = rows
        .iter()
        .find(|row| row.contains("Add group"))
        .expect("inline action row");
    assert!(
        bar.contains("Enabled"),
        "inline actions share one button bar: {rows:#?}"
    );
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Action("toggle_button".to_owned()))
    );
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        page(&app).focusables.get(page(&app).focus),
        Some(&FocusItem::Selection("groups_table".to_owned()))
    );
    press(&mut app, KeyCode::Delete);
    assert!(
        fixture
            .log_entries()
            .iter()
            .any(|entry| entry == "invoke:fixture.delete"),
        "Delete dispatches the selected row: {:?}",
        fixture.log_entries()
    );
    assert_eq!(page(&app).view_result.state["name"], "alpha");
}
