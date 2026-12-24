// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui_glamour::widgets::{
    help,
    key::{self, Binding},
};

use crate::app::{App, FocusItem, Overlay, Screen};
use crate::theme::glyph;

fn put(buf: &mut Buffer, x: u16, y: u16, width: u16, value: &str, style: Style) -> u16 {
    if width == 0 || !buf.area.contains(Position::new(x, y)) {
        return 0;
    }
    let (end, _) = buf.set_stringn(x, y, value, usize::from(width), style);
    end.saturating_sub(x)
}

/// Render the rtop-style segmented title with triangle caps and gradient rule.
pub fn render_title(buf: &mut Buffer, area: Rect, app: &App) {
    if area.width < 3 || area.height == 0 {
        return;
    }
    let theme = app.theme;
    let first = theme.processing[2];
    let mut segments = vec![(" Raven Setup ".to_owned(), first, theme.fg)];
    let context = match &app.screen {
        Screen::Page(page) => format!(" {} > {} ", page.class_title, page.title),
        Screen::Browser => app
            .navigation
            .rows()
            .get(app.nav_cursor)
            .map(|row| format!(" {} ", row.label))
            .unwrap_or_else(|| " Control centre ".to_owned()),
    };
    segments.push((context, theme.processing[3], theme.success[2]));
    if let Some(label) = overlay_label(app.overlay.as_ref()) {
        segments.push((format!(" {label} "), theme.processing[4], theme.fg));
    }
    let y = area.y;
    let end = area.right().saturating_sub(1);
    let mut x = area.x.saturating_add(1);
    x += put(
        buf,
        x,
        y,
        end.saturating_sub(x),
        glyph("\u{e0b2}", "<", app.ascii),
        Style::new().fg(first),
    );
    let mut previous = first;
    for (index, (text, background, foreground)) in segments.into_iter().enumerate() {
        if index > 0 {
            x += put(
                buf,
                x,
                y,
                end.saturating_sub(x),
                glyph("\u{e0b0}", ">", app.ascii),
                Style::new().fg(previous).bg(background),
            );
        }
        x += put(
            buf,
            x,
            y,
            end.saturating_sub(x),
            &text,
            Style::new().fg(foreground).bg(background),
        );
        previous = background;
    }
    x += put(
        buf,
        x,
        y,
        end.saturating_sub(x),
        glyph("\u{e0b0}", ">", app.ascii),
        Style::new().fg(previous),
    );
    let stops = end.saturating_sub(x).div_ceil(3).min(4);
    for (offset, fill_x) in (x..end).enumerate() {
        let t = if stops > 1 {
            (offset / 3).min(usize::from(stops - 1)) as f32 / f32::from(stops - 1)
        } else {
            1.0
        };
        put(
            buf,
            fill_x,
            y,
            1,
            glyph("─", "-", app.ascii),
            Style::new().fg(crate::theme::title_gradient(previous, first, t)),
        );
    }
}

fn overlay_label(overlay: Option<&Overlay>) -> Option<&'static str> {
    match overlay {
        None => None,
        Some(Overlay::Search(_)) => Some("Search"),
        Some(Overlay::Help) => Some("Help"),
        Some(Overlay::Plan(_)) => Some("Plan preview"),
        Some(Overlay::TransactionDetail(_)) => Some("Transaction"),
        Some(Overlay::Transactions(_)) => Some("Transactions"),
        Some(Overlay::OperationDetail(_)) => Some("Operation"),
        Some(Overlay::Operations(_)) => Some("Operations"),
        Some(Overlay::Capabilities(_)) => Some("Capabilities"),
        Some(Overlay::Schema(_)) => Some("Form"),
        Some(Overlay::Result { .. }) => Some("Result"),
    }
}

fn bind(keys: &'static [&'static str], label: &'static str, description: &'static str) -> Binding {
    Binding::new([key::with_keys(keys), key::with_help(label, description)])
}

struct FooterKeyMap {
    short: Vec<Binding>,
    full: Vec<Vec<Binding>>,
}

impl help::KeyMap for FooterKeyMap {
    fn short_help(&self) -> Vec<Binding> {
        self.short.clone()
    }

    fn full_help(&self) -> Vec<Vec<Binding>> {
        self.full.clone()
    }
}

fn footer_map(app: &App) -> FooterKeyMap {
    let navigation = vec![
        bind(&["up", "k"], "↑/k", "move up"),
        bind(&["down", "j"], "↓/j", "move down"),
        bind(&["enter"], "Enter", "open"),
        bind(&["/"], "/", "search"),
        bind(&["?"], "?", "help"),
        bind(&["q"], "q", "quit"),
    ];
    let page = vec![
        bind(&["tab"], "Tab", "next field"),
        bind(&["shift+tab"], "Shift-Tab", "previous field"),
        bind(&["enter"], "Enter", "commit / activate"),
        bind(&["ctrl+p", "p"], "p", "preview plan"),
        bind(&["ctrl+a", "a"], "a", "apply plan"),
        bind(&["ctrl+f", "f"], "f", "capabilities"),
        bind(&["ctrl+t", "t"], "t", "transactions"),
        bind(&["ctrl+o", "o"], "o", "operations"),
        bind(&["?"], "?", "help"),
        bind(&["esc"], "Esc", "cancel page"),
    ];
    let text_page = vec![
        bind(&["tab"], "Tab", "next field"),
        bind(&["enter"], "Enter", "commit"),
        bind(&["ctrl+p"], "Ctrl+P", "preview plan"),
        bind(&["ctrl+a"], "Ctrl+A", "apply plan"),
        bind(&["ctrl+f"], "Ctrl+F", "capabilities"),
        bind(&["ctrl+t"], "Ctrl+T", "transactions"),
        bind(&["ctrl+o"], "Ctrl+O", "operations"),
        bind(&["esc"], "Esc", "cancel page"),
    ];
    let dialog = vec![bind(&["esc"], "Esc", "close")];
    let full = vec![navigation.clone(), page.clone(), dialog.clone()];
    let (short, full) = match &app.overlay {
        Some(Overlay::Search(_)) => (
            vec![
                bind(&["tab"], "type", "filter"),
                bind(&["enter"], "Enter", "accept / open"),
                bind(&["esc"], "Esc", "close"),
            ],
            vec![
                vec![bind(&["tab"], "type", "filter results")],
                vec![bind(&["enter"], "Enter", "accept filter / open result")],
                dialog.clone(),
            ],
        ),
        Some(Overlay::Help) => (dialog.clone(), full),
        Some(Overlay::Plan(_)) => (
            vec![
                bind(&["enter", "a"], "Enter/a", "apply"),
                bind(&["esc"], "Esc", "cancel"),
            ],
            vec![vec![
                bind(&["enter", "a"], "Enter/a", "apply plan"),
                bind(&["esc"], "Esc", "cancel plan"),
            ]],
        ),
        Some(Overlay::TransactionDetail(summary)) => {
            let mut short = Vec::new();
            let mut group = Vec::new();
            if summary.state == raven_setup::transaction::TransactionState::AwaitingConfirmation {
                let confirm = bind(&["c"], "c", "confirm");
                short.push(confirm.clone());
                group.push(confirm);
            }
            if summary
                .rollback
                .as_ref()
                .is_some_and(|rollback| rollback.available)
            {
                let rollback = bind(&["r"], "r", "rollback");
                short.push(rollback.clone());
                group.push(rollback);
            }
            let close = bind(&["esc"], "Esc", "close");
            short.push(close.clone());
            group.push(close);
            (short, vec![group])
        }
        Some(Overlay::Transactions(_)) => (
            vec![
                bind(&["up", "down"], "↑/↓", "select"),
                bind(&["enter"], "Enter", "details"),
                bind(&["esc"], "Esc", "close"),
            ],
            vec![
                vec![
                    bind(&["up", "k"], "↑/k", "move up"),
                    bind(&["down", "j"], "↓/j", "move down"),
                    bind(&["enter"], "Enter", "details"),
                    bind(&["c"], "c", "confirm"),
                    bind(&["r"], "r", "rollback"),
                ],
                dialog.clone(),
            ],
        ),
        Some(Overlay::OperationDetail(status)) => {
            let mut short = Vec::new();
            if status.cancellable {
                short.push(bind(&["x"], "x", "cancel"));
            }
            short.push(bind(&["esc"], "Esc", "close"));
            (short, vec![dialog.clone()])
        }
        Some(Overlay::Operations(_)) => (
            vec![
                bind(&["up", "down"], "↑/↓", "select"),
                bind(&["enter"], "Enter", "details"),
                bind(&["x"], "x", "cancel"),
                bind(&["esc"], "Esc", "close"),
            ],
            vec![
                vec![
                    bind(&["up", "k"], "↑/k", "move up"),
                    bind(&["down", "j"], "↓/j", "move down"),
                    bind(&["enter"], "Enter", "details"),
                    bind(&["x"], "x", "cancel"),
                ],
                dialog.clone(),
            ],
        ),
        Some(Overlay::Capabilities(_)) => (
            vec![
                bind(&["up", "down"], "↑/↓", "select"),
                bind(&["enter"], "Enter", "form"),
                bind(&["esc"], "Esc", "close"),
            ],
            vec![
                vec![
                    bind(&["up", "k"], "↑/k", "move up"),
                    bind(&["down", "j"], "↓/j", "move down"),
                    bind(&["enter"], "Enter", "open schema form"),
                ],
                dialog.clone(),
            ],
        ),
        Some(Overlay::Schema(_)) => (
            vec![
                bind(&["tab"], "Tab", "next"),
                bind(&["ctrl+s"], "Ctrl+S", "submit"),
                bind(&["esc"], "Esc", "cancel"),
            ],
            vec![
                vec![
                    bind(&["tab"], "Tab", "next field"),
                    bind(&["shift+tab"], "Shift-Tab", "previous field"),
                    bind(&["ctrl+s"], "Ctrl+S", "submit form"),
                ],
                vec![bind(&["esc"], "Esc", "cancel form")],
            ],
        ),
        Some(Overlay::Result { .. }) => (dialog.clone(), vec![dialog.clone()]),
        None => match &app.screen {
            Screen::Page(page_state) => {
                let focused_text = matches!(
                    page_state.focusables.get(page_state.focus),
                    Some(FocusItem::Field(id)) if page_state.fields.get(id).is_some_and(|field| {
                        matches!(
                            field.control,
                            crate::view::FieldControl::Text { .. }
                                | crate::view::FieldControl::Secret { .. }
                                | crate::view::FieldControl::Numeric { .. }
                                | crate::view::FieldControl::Multiline { .. }
                                | crate::view::FieldControl::Json { .. }
                        )
                    })
                );
                if focused_text {
                    (text_page, full)
                } else {
                    (page, full)
                }
            }
            Screen::Browser => (navigation, full),
        },
    };
    FooterKeyMap { short, full }
}

fn help_styles(theme: crate::theme::DashboardTheme) -> help::Styles {
    help::Styles {
        ellipsis: Style::new().fg(theme.muted),
        short_key: Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
        short_desc: Style::new().fg(theme.muted),
        short_separator: Style::new().fg(theme.divider),
        full_key: Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
        full_desc: Style::new().fg(theme.fg),
        full_separator: Style::new().fg(theme.divider),
    }
}

/// Render the glamour help line for the current app state.
pub fn render_help_keymap(buf: &mut Buffer, area: Rect, app: &App) -> help::Model {
    let map = footer_map(app);
    let mut model = help::Model::new();
    model.set_width(area.width as usize);
    model.styles = help_styles(app.theme);
    if area.width > 0 && area.height > 0 {
        model.render(area, buf, &map);
    }
    model
}

/// Grouped key reference for the current context, used by the help dialog.
pub(crate) fn help_groups(app: &App) -> Vec<(&'static str, Vec<Binding>)> {
    let overlay = match app.overlay.as_ref() {
        Some(Overlay::Help) => None,
        other => other,
    };
    let mut groups = match overlay {
        Some(Overlay::Search(_)) => vec![(
            "Search",
            vec![
                bind(&["tab"], "type", "filter results"),
                bind(&["enter"], "Enter", "accept filter / open result"),
                bind(&["esc"], "Esc", "close"),
            ],
        )],
        Some(Overlay::Plan(_)) => vec![(
            "Plan preview",
            vec![
                bind(&["enter", "a"], "Enter/a", "apply plan"),
                bind(&["esc"], "Esc", "cancel plan"),
            ],
        )],
        Some(Overlay::TransactionDetail(summary)) => {
            let mut bindings = Vec::new();
            if summary.state == raven_setup::transaction::TransactionState::AwaitingConfirmation {
                bindings.push(bind(&["c"], "c", "confirm transaction"));
            }
            if summary
                .rollback
                .as_ref()
                .is_some_and(|rollback| rollback.available)
            {
                bindings.push(bind(&["r"], "r", "rollback transaction"));
            }
            bindings.push(bind(&["esc"], "Esc", "close"));
            vec![("Transaction", bindings)]
        }
        Some(Overlay::Transactions(_)) => vec![(
            "Transactions",
            vec![
                bind(&["up", "k"], "↑/k", "previous transaction"),
                bind(&["down", "j"], "↓/j", "next transaction"),
                bind(&["enter"], "Enter", "transaction details"),
                bind(&["c"], "c", "confirm selected"),
                bind(&["r"], "r", "rollback selected"),
                bind(&["esc"], "Esc", "close"),
            ],
        )],
        Some(Overlay::OperationDetail(status)) => {
            let mut bindings = Vec::new();
            if status.cancellable {
                bindings.push(bind(&["x"], "x", "cancel operation"));
            }
            bindings.push(bind(&["r"], "r", "refresh progress"));
            bindings.push(bind(&["esc"], "Esc", "close"));
            vec![("Operation", bindings)]
        }
        Some(Overlay::Operations(_)) => vec![(
            "Operations",
            vec![
                bind(&["up", "k"], "↑/k", "previous operation"),
                bind(&["down", "j"], "↓/j", "next operation"),
                bind(&["enter"], "Enter", "operation details"),
                bind(&["x"], "x", "cancel selected"),
                bind(&["esc"], "Esc", "close"),
            ],
        )],
        Some(Overlay::Capabilities(_)) => vec![(
            "Capabilities",
            vec![
                bind(&["up", "k"], "↑/k", "previous capability"),
                bind(&["down", "j"], "↓/j", "next capability"),
                bind(&["enter"], "Enter", "open schema form"),
                bind(&["esc"], "Esc", "close"),
            ],
        )],
        Some(Overlay::Schema(_)) => vec![
            (
                "Form",
                vec![
                    bind(&["tab"], "Tab", "next field"),
                    bind(&["shift+tab"], "Shift-Tab", "previous field"),
                    bind(&["enter"], "Enter", "next field / submit"),
                    bind(&["ctrl+s"], "Ctrl+S", "submit form"),
                ],
            ),
            ("Form actions", vec![bind(&["esc"], "Esc", "cancel form")]),
        ],
        Some(Overlay::Result { .. }) => {
            vec![("Result", vec![bind(&["esc"], "Esc", "close")])]
        }
        Some(Overlay::Help) => Vec::new(),
        None => match &app.screen {
            Screen::Page(page_state) => {
                let focused_text = matches!(
                    page_state.focusables.get(page_state.focus),
                    Some(FocusItem::Field(id)) if page_state.fields.get(id).is_some_and(|field| {
                        matches!(
                            field.control,
                            crate::view::FieldControl::Text { .. }
                                | crate::view::FieldControl::Secret { .. }
                                | crate::view::FieldControl::Numeric { .. }
                                | crate::view::FieldControl::Multiline { .. }
                                | crate::view::FieldControl::Json { .. }
                        )
                    })
                );
                let mut form = vec![
                    bind(&["tab"], "Tab", "next field"),
                    bind(&["shift+tab"], "Shift-Tab", "previous field"),
                    bind(&["enter"], "Enter", "commit / activate"),
                ];
                if focused_text {
                    form.push(bind(&["type"], "type", "edit focused field"));
                    form.push(bind(&["backspace"], "Backspace", "delete character"));
                    form.push(bind(&["esc"], "Esc", "cancel page"));
                    vec![
                        ("Form", form),
                        (
                            "Commands",
                            vec![
                                bind(&["ctrl+p"], "Ctrl+P", "preview plan"),
                                bind(&["ctrl+a"], "Ctrl+A", "apply plan"),
                                bind(&["ctrl+f"], "Ctrl+F", "capabilities"),
                                bind(&["ctrl+t"], "Ctrl+T", "transactions"),
                                bind(&["ctrl+o"], "Ctrl+O", "operations"),
                            ],
                        ),
                    ]
                } else {
                    form.push(bind(&["esc"], "Esc", "cancel page"));
                    vec![
                        ("Form", form),
                        (
                            "Commands",
                            vec![
                                bind(&["p"], "p", "preview plan"),
                                bind(&["a"], "a", "apply plan"),
                                bind(&["f"], "f", "capabilities"),
                                bind(&["t"], "t", "transactions"),
                                bind(&["o"], "o", "operations"),
                                bind(&["?"], "?", "help"),
                            ],
                        ),
                    ]
                }
            }
            Screen::Browser => vec![
                (
                    "Navigation",
                    vec![
                        bind(&["up", "k"], "↑/k", "move selection up"),
                        bind(&["down", "j"], "↓/j", "move selection down"),
                        bind(&["enter"], "Enter", "open page"),
                        bind(&["/"], "/", "search modules and capabilities"),
                        bind(&["r"], "r", "refresh catalog"),
                        bind(&["?"], "?", "help"),
                        bind(&["q"], "q", "quit"),
                    ],
                ),
                (
                    "Application",
                    vec![
                        bind(&["t"], "t", "transactions"),
                        bind(&["o"], "o", "operations"),
                        bind(&["ctrl+c"], "Ctrl+C", "quit immediately"),
                    ],
                ),
            ],
        },
    };
    if matches!(app.overlay, Some(Overlay::Help)) {
        groups.push(("Help", vec![bind(&["esc", "?"], "Esc/?", "close help")]));
    }
    groups
}
