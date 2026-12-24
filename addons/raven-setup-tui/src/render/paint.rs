// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Widget};
use ratatui_glamour::{
    border::Border,
    list::List as GlamourList,
    rule, surface,
    table::Table as GlamourTable,
    tree::{Tree as GlamourTree, TreeNode, rounded_enumerator},
    widgets::{
        diff::Model as DiffModel,
        progress::{self, Model as ProgressModel},
        textarea, textinput,
    },
};
use raven_setup::operation::OperationState;
use raven_setup::session::{ViewNode, ViewNodeKind};
use raven_setup::transaction::TransactionState;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use super::title::{render_full_help, render_help_keymap, render_title};
use crate::app::{
    App, CapabilityPickerState, FocusItem, OperationListState, Overlay, PageState,
    SchemaOverlayState, Screen, StatusLevel, TransactionListState,
};
use crate::nav::{NavRowKind, Navigation, collapsed_single_class};
use crate::theme::{DashboardTheme, glyph};
use crate::view::{FieldControl, SchemaField};

/// Draw the whole TUI into a buffer.
pub fn draw(area: Rect, buf: &mut Buffer, app: &mut App) {
    if area.is_empty() {
        return;
    }
    let theme = app.theme;
    let ascii = app.ascii;
    buf.set_style(area, Style::new().fg(theme.fg).bg(theme.surface));
    render_title(buf, Rect::new(area.x, area.y, area.width, 1), app);
    if area.height < 4 {
        return;
    }
    let body_height = area.height - 3;
    let body = Rect::new(area.x, area.y + 1, area.width, body_height);
    let status_area = Rect::new(area.x, body.bottom(), area.width, 1);
    let help_area = Rect::new(area.x, area.bottom() - 1, area.width, 1);

    {
        let App {
            navigation,
            nav_cursor,
            screen,
            ..
        } = app;
        let nav_cursor = *nav_cursor;
        let (nav_area, content_area) = body_layout(body, ascii, buf, theme);
        draw_nav(buf, nav_area, navigation, nav_cursor, theme, ascii);
        match screen {
            Screen::Browser => {
                draw_browser_content(buf, content_area, navigation, nav_cursor, theme);
            }
            Screen::Page(page) => {
                draw_page(buf, content_area, page, theme, ascii);
            }
        }
    }

    if let Some(status) = &app.status {
        let style = match status.level {
            StatusLevel::Info => Style::new().fg(theme.muted),
            StatusLevel::Success => Style::new().fg(theme.success[2]),
            StatusLevel::Error => Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
        };
        let prefix = match status.level {
            StatusLevel::Info => glyph("·", "-", ascii),
            StatusLevel::Success => glyph("✓", "+", ascii),
            StatusLevel::Error => glyph("!", "!", ascii),
        };
        let text = format!(" {prefix} {}", status.text);
        if status_area.width > 1 {
            buf.set_stringn(
                status_area.x,
                status_area.y,
                &text,
                usize::from(status_area.width.saturating_sub(1)),
                style,
            );
        }
    }
    render_help_keymap(buf, help_area, app);
    draw_overlay(buf, body, app);
}

/// Render one snapshot buffer (used by `--snapshot` and tests).
pub fn render_buffer(app: &mut App, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    draw(area, &mut buf, app);
    buf
}

fn body_layout(body: Rect, ascii: bool, buf: &mut Buffer, theme: DashboardTheme) -> (Rect, Rect) {
    if body.width < 88 || body.height < 10 {
        let nav_height = (body.height / 3)
            .clamp(4, 7)
            .min(body.height.saturating_sub(3));
        let nav = Rect::new(body.x, body.y, body.width, nav_height);
        let content = Rect::new(
            body.x,
            body.y + nav_height,
            body.width,
            body.height - nav_height,
        );
        (nav, content)
    } else {
        let nav_width = (body.width / 4).clamp(24, 32);
        let nav = Rect::new(body.x, body.y, nav_width, body.height);
        let divider_x = body.x + nav_width;
        for y in body.y..body.bottom() {
            put(
                buf,
                divider_x,
                y,
                1,
                glyph("│", "|", ascii),
                Style::new().fg(theme.divider),
            );
        }
        let content = Rect::new(
            divider_x + 1,
            body.y,
            body.width.saturating_sub(nav_width + 1),
            body.height,
        );
        (nav, content)
    }
}

fn draw_nav(
    buf: &mut Buffer,
    area: Rect,
    navigation: &Navigation,
    cursor: usize,
    theme: DashboardTheme,
    ascii: bool,
) {
    if area.width < 4 || area.height == 0 {
        return;
    }
    rule::dashed_title(
        Rect::new(area.x, area.y, area.width, 1),
        buf,
        "Navigation",
        theme.highlight,
        theme.primary,
        theme.processing[0],
    );
    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    if body.height == 0 {
        return;
    }
    let enumerator = move |siblings: &[TreeNode], index: usize| -> String {
        let last = index + 1 == siblings.len();
        if ascii {
            if last { "`- ".into() } else { "|- ".into() }
        } else if last {
            "╰─ ".into()
        } else {
            "├─ ".into()
        }
    };
    let indenter = move |siblings: &[TreeNode], index: usize| -> String {
        let last = index + 1 == siblings.len();
        if ascii {
            if last { "   ".into() } else { "|  ".into() }
        } else if last {
            "   ".into()
        } else {
            "│  ".into()
        }
    };
    let mut tree = GlamourTree::new()
        .width(area.width)
        .enumerator(enumerator)
        .indenter(indenter)
        .enumerator_style(Style::new().fg(theme.divider))
        .indenter_style(Style::new().fg(theme.divider))
        .item_style(Style::new().fg(theme.fg));
    for category in &navigation.categories {
        let mut category_node = TreeNode::new(category.title.clone());
        if let Some(class) = collapsed_single_class(category) {
            for page in &class.pages {
                category_node.push(TreeNode::new(page.title.clone()));
            }
            for extension in &class.extensions {
                category_node.push(TreeNode::new(extension.id.clone()));
            }
        } else {
            for class in &category.classes {
                let mut class_node = TreeNode::new(class.title.clone());
                for page in &class.pages {
                    class_node.push(TreeNode::new(page.title.clone()));
                }
                for extension in &class.extensions {
                    class_node.push(TreeNode::new(extension.id.clone()));
                }
                category_node.push(class_node);
            }
        }
        for extension in &category.extensions {
            category_node.push(TreeNode::new(extension.id.clone()));
        }
        tree.push(category_node);
    }
    let lines = tree.lines();
    if lines.is_empty() {
        let _ = ascii;
        put(
            buf,
            body.x,
            body.y,
            body.width,
            "No modules discovered",
            Style::new().fg(theme.muted),
        );
        return;
    }
    let visible = body.height as usize;
    let start = if cursor >= visible {
        cursor + 1 - visible
    } else {
        0
    };
    for (row, line) in lines.iter().enumerate().skip(start).take(visible) {
        let y = body.y + (row - start) as u16;
        if row == cursor {
            let selected: Vec<Span<'static>> = line
                .spans
                .iter()
                .map(|span| {
                    Span::styled(
                        span.content.to_string(),
                        Style::new()
                            .fg(theme.fg)
                            .bg(theme.selected)
                            .add_modifier(Modifier::BOLD),
                    )
                })
                .collect();
            let selected = Line::from(selected);
            buf.set_line(body.x, y, &selected, body.width);
        } else {
            buf.set_line(body.x, y, line, body.width);
        }
    }
}

fn draw_browser_content(
    buf: &mut Buffer,
    area: Rect,
    navigation: &Navigation,
    cursor: usize,
    theme: DashboardTheme,
) {
    if area.width < 8 || area.height == 0 {
        return;
    }
    let heading = navigation
        .rows()
        .get(cursor)
        .map(|row| row.label.clone())
        .unwrap_or_else(|| "Overview".to_owned());
    rule::dashed_title(
        Rect::new(area.x, area.y, area.width, 1),
        buf,
        &heading,
        theme.highlight,
        theme.primary,
        theme.processing[0],
    );
    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    if body.height == 0 {
        return;
    }
    let Some(row) = navigation.rows().get(cursor).cloned() else {
        put(
            buf,
            body.x,
            body.y,
            body.width,
            "No modules discovered. Press r to refresh.",
            Style::new().fg(theme.muted),
        );
        return;
    };
    let mut y = body.y;
    let bottom = body.bottom();
    let line = |target: &mut Buffer, text: String, style: Style, y: &mut u16| {
        if *y < bottom {
            put(target, body.x, *y, body.width, &text, style);
            *y += 1;
        }
    };
    match row.kind {
        NavRowKind::Class { category, class }
        | NavRowKind::Page {
            category, class, ..
        } => {
            let Some(class_node) = navigation
                .categories
                .get(category)
                .and_then(|category| category.classes.get(class))
            else {
                return;
            };
            line(
                buf,
                class_node.title.clone(),
                Style::new()
                    .fg(theme.highlight)
                    .add_modifier(Modifier::BOLD),
                &mut y,
            );
            line(
                buf,
                format!(
                    "module {} v{}   category {}   state {:?}",
                    class_node.module,
                    class_node.version,
                    navigation.categories[category].title,
                    class_node.state
                ),
                Style::new().fg(theme.muted),
                &mut y,
            );
            if let NavRowKind::Page { page, .. } = &row.kind
                && let Some(page_node) = class_node.pages.get(*page)
            {
                line(
                    buf,
                    format!("page {} ({})", page_node.title, page_node.id),
                    Style::new().fg(theme.primary),
                    &mut y,
                );
            }
            if y < bottom {
                y += 1;
            }
            if y < bottom {
                line(
                    buf,
                    "Pages".to_owned(),
                    Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
                    &mut y,
                );
            }
            let pages: Vec<String> = class_node
                .pages
                .iter()
                .map(|page| format!("{}  [{}]", page.title, page.id))
                .collect();
            if y < bottom && !pages.is_empty() {
                let list = GlamourList::new()
                    .width(body.width.saturating_sub(2))
                    .items(pages)
                    .item_style(Style::new().fg(theme.fg))
                    .enumerator_style(Style::new().fg(theme.primary));
                let height = class_node.pages.len() as u16;
                let list_area = Rect::new(
                    body.x + 2,
                    y,
                    body.width.saturating_sub(2),
                    height.min(bottom - y),
                );
                (&list).render(list_area, buf);
                y = y.saturating_add(height).min(bottom);
            }
            if y < bottom {
                y += 1;
            }
            if y < bottom {
                line(
                    buf,
                    "Capabilities".to_owned(),
                    Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
                    &mut y,
                );
            }
            let caps: Vec<String> = class_node
                .capabilities
                .iter()
                .map(|capability| {
                    format!(
                        "{}  [{}]  {}",
                        capability.id,
                        kind_name(capability.kind),
                        capability.summary
                    )
                })
                .collect();
            if y < bottom && !caps.is_empty() {
                let list = GlamourList::new()
                    .width(body.width.saturating_sub(2))
                    .items(caps)
                    .item_style(Style::new().fg(theme.fg))
                    .enumerator_style(Style::new().fg(theme.primary));
                let height = class_node.capabilities.len() as u16;
                let list_area = Rect::new(
                    body.x + 2,
                    y,
                    body.width.saturating_sub(2),
                    height.min(bottom - y),
                );
                (&list).render(list_area, buf);
                y = y.saturating_add(height).min(bottom);
            }
            if y < bottom {
                line(
                    buf,
                    "Press Enter to open  ·  / to search  ·  ? for help".to_owned(),
                    Style::new().fg(theme.muted),
                    &mut y,
                );
            }
        }
        NavRowKind::Category { category } => {
            let Some(category_node) = navigation.categories.get(category) else {
                return;
            };
            line(
                buf,
                category_node.title.clone(),
                Style::new()
                    .fg(theme.highlight)
                    .add_modifier(Modifier::BOLD),
                &mut y,
            );
            if let Some(class_node) = collapsed_single_class(category_node) {
                line(
                    buf,
                    format!(
                        "module {} v{}   state {:?}",
                        class_node.module, class_node.version, class_node.state
                    ),
                    Style::new().fg(theme.muted),
                    &mut y,
                );
                if y < bottom {
                    y += 1;
                }
                let pages: Vec<String> = class_node
                    .pages
                    .iter()
                    .map(|page| format!("{}  [{}]", page.title, page.id))
                    .collect();
                if !pages.is_empty() && y < bottom {
                    let list = GlamourList::new()
                        .width(body.width.saturating_sub(2))
                        .items(pages)
                        .item_style(Style::new().fg(theme.fg))
                        .enumerator_style(Style::new().fg(theme.primary));
                    let height = class_node.pages.len() as u16;
                    let list_area = Rect::new(
                        body.x + 2,
                        y,
                        body.width.saturating_sub(2),
                        height.min(bottom - y),
                    );
                    (&list).render(list_area, buf);
                    y = y.saturating_add(height).min(bottom);
                }
                if y < bottom {
                    y += 1;
                }
                let caps: Vec<String> = class_node
                    .capabilities
                    .iter()
                    .map(|capability| {
                        format!(
                            "{}  [{}]  {}",
                            capability.id,
                            kind_name(capability.kind),
                            capability.summary
                        )
                    })
                    .collect();
                if !caps.is_empty() && y < bottom {
                    let list = GlamourList::new()
                        .width(body.width.saturating_sub(2))
                        .items(caps)
                        .item_style(Style::new().fg(theme.fg))
                        .enumerator_style(Style::new().fg(theme.primary));
                    let height = class_node.capabilities.len() as u16;
                    let list_area = Rect::new(
                        body.x + 2,
                        y,
                        body.width.saturating_sub(2),
                        height.min(bottom - y),
                    );
                    (&list).render(list_area, buf);
                }
            } else {
                line(
                    buf,
                    format!("{} class module(s)", category_node.classes.len()),
                    Style::new().fg(theme.muted),
                    &mut y,
                );
                if y < bottom {
                    y += 1;
                }
                let classes: Vec<String> = category_node
                    .classes
                    .iter()
                    .map(|class| format!("{}  [{}]", class.title, class.id))
                    .collect();
                if !classes.is_empty() && y < bottom {
                    let list = GlamourList::new()
                        .width(body.width.saturating_sub(2))
                        .items(classes)
                        .item_style(Style::new().fg(theme.fg))
                        .enumerator_style(Style::new().fg(theme.primary));
                    let height = category_node.classes.len() as u16;
                    let list_area = Rect::new(
                        body.x + 2,
                        y,
                        body.width.saturating_sub(2),
                        height.min(bottom - y),
                    );
                    (&list).render(list_area, buf);
                }
            }
        }
        NavRowKind::Extension { id } => {
            line(
                buf,
                format!("extension {id}"),
                Style::new()
                    .fg(theme.highlight)
                    .add_modifier(Modifier::BOLD),
                &mut y,
            );
            line(
                buf,
                "Installed extension contributed by live discovery.".to_owned(),
                Style::new().fg(theme.muted),
                &mut y,
            );
        }
    }
}

fn draw_page(
    buf: &mut Buffer,
    area: Rect,
    page: &mut PageState,
    theme: DashboardTheme,
    ascii: bool,
) {
    if area.width < 8 || area.height == 0 {
        return;
    }
    let heading = format!("{} > {}", page.class_title, page.title);
    rule::dashed_title(
        Rect::new(area.x, area.y, area.width, 1),
        buf,
        &heading,
        theme.highlight,
        theme.primary,
        theme.processing[0],
    );
    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    if body.height == 0 {
        return;
    }
    let view = page.view.clone();
    let focus = page.focusables.get(page.focus).cloned();
    let node_count = count_nodes(&view.nodes);
    let bound = (node_count * 18 + 96).clamp(64, 2048) as u16;
    let offscreen_height = bound.max(body.height + 32);
    let mut offscreen = Buffer::empty(Rect::new(0, 0, body.width, offscreen_height));
    offscreen.set_style(
        Rect::new(0, 0, body.width, offscreen_height),
        Style::new().fg(theme.fg).bg(theme.surface),
    );
    let mut y = 0u16;
    draw_nodes(
        &view.nodes,
        page,
        theme,
        ascii,
        focus.as_ref(),
        body.width,
        &mut offscreen,
        &mut y,
    );
    if !page.validation.valid || !page.validation.warnings.is_empty() {
        if y > 0 {
            y = y.saturating_add(1);
        }
        for issue in &page.validation.errors {
            let path = issue
                .path
                .as_deref()
                .map(|path| format!("{path}: "))
                .unwrap_or_default();
            put(
                &mut offscreen,
                2,
                y,
                body.width.saturating_sub(4),
                &format!("! {path}{}", issue.message),
                Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
            );
            y = y.saturating_add(1);
        }
        for issue in &page.validation.warnings {
            let path = issue
                .path
                .as_deref()
                .map(|path| format!("{path}: "))
                .unwrap_or_default();
            put(
                &mut offscreen,
                2,
                y,
                body.width.saturating_sub(4),
                &format!("! warning: {path}{}", issue.message),
                Style::new().fg(theme.warning[2]),
            );
            y = y.saturating_add(1);
        }
    }
    let total = y.min(offscreen_height);
    let visible = body.height as usize;
    let max_scroll = usize::from(total).saturating_sub(visible);
    if page.scroll > max_scroll {
        page.scroll = max_scroll;
    }
    for row in 0..visible {
        let src_y = page.scroll + row;
        if src_y >= usize::from(total) {
            break;
        }
        for x in 0..body.width {
            let src = offscreen[(x, src_y as u16)].clone();
            if let Some(dst) = buf.cell_mut(Position::new(body.x + x, body.y + row as u16)) {
                *dst = src;
            }
        }
    }
}

fn count_nodes(nodes: &[ViewNode]) -> usize {
    nodes
        .iter()
        .map(|node| 1 + count_nodes(&node.children))
        .sum::<usize>()
}

#[allow(clippy::too_many_arguments)]
fn draw_nodes(
    nodes: &[ViewNode],
    page: &mut PageState,
    theme: DashboardTheme,
    ascii: bool,
    focus: Option<&FocusItem>,
    width: u16,
    buf: &mut Buffer,
    y: &mut u16,
) {
    for node in nodes {
        draw_node(node, page, theme, ascii, focus, width, buf, y);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_node(
    node: &ViewNode,
    page: &mut PageState,
    theme: DashboardTheme,
    ascii: bool,
    focus: Option<&FocusItem>,
    width: u16,
    buf: &mut Buffer,
    y: &mut u16,
) {
    let max_y = buf.area.height;
    if *y >= max_y {
        return;
    }
    let title = node
        .title
        .clone()
        .or_else(|| node.label.clone())
        .unwrap_or_default();
    match node.kind {
        ViewNodeKind::Section => {
            if !title.trim().is_empty() {
                put(
                    buf,
                    1,
                    *y,
                    width.saturating_sub(2),
                    &format!("{} {}", glyph("▸", "*", ascii), title),
                    Style::new()
                        .fg(theme.highlight)
                        .add_modifier(Modifier::BOLD),
                );
                *y += 1;
            }
            draw_nodes(&node.children, page, theme, ascii, focus, width, buf, y);
        }
        ViewNodeKind::Form
        | ViewNodeKind::ActionBar
        | ViewNodeKind::Conditional
        | ViewNodeKind::Dialogs => {
            draw_nodes(&node.children, page, theme, ascii, focus, width, buf, y);
        }
        ViewNodeKind::Wizard => {
            let count = node.children.len();
            for (index, child) in node.children.iter().enumerate() {
                if count > 1 {
                    let title = child
                        .title
                        .clone()
                        .or_else(|| child.label.clone())
                        .unwrap_or_else(|| format!("Step {}", index + 1));
                    put(
                        buf,
                        1,
                        *y,
                        width.saturating_sub(2),
                        &format!("Step {}/{}: {title}", index + 1, count),
                        Style::new().fg(theme.average).add_modifier(Modifier::BOLD),
                    );
                    *y += 1;
                }
                draw_nodes(
                    std::slice::from_ref(child),
                    page,
                    theme,
                    ascii,
                    focus,
                    width,
                    buf,
                    y,
                );
            }
        }
        ViewNodeKind::Text
        | ViewNodeKind::Secret
        | ViewNodeKind::Numeric
        | ViewNodeKind::Boolean
        | ViewNodeKind::Choice
        | ViewNodeKind::Multiline => {
            let focused = matches!(focus, Some(FocusItem::Field(id)) if id == &node.id);
            let label_width = (width / 3).clamp(10, 22).min(width.saturating_sub(4));
            let Some(field) = page.fields.get_mut(&node.id) else {
                let label = if title.is_empty() {
                    node.id.clone()
                } else {
                    title
                };
                put(
                    buf,
                    1,
                    *y,
                    width.saturating_sub(2),
                    &format!("{label}: {}", value_text(&node.value)),
                    Style::new().fg(theme.fg),
                );
                *y += 1;
                return;
            };
            let label_style = if focused {
                Style::new().fg(theme.primary).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(theme.muted)
            };
            match &mut field.control {
                FieldControl::Boolean { .. } => {
                    if focused {
                        put(
                            buf,
                            0,
                            *y,
                            1,
                            glyph("▸", ">", ascii),
                            Style::new().fg(theme.primary),
                        );
                    }
                    style_control(&mut field.control, theme, focused);
                    let area = Rect::new(2, *y, width.saturating_sub(2), 1);
                    field.control.render(area, buf);
                    *y += 1;
                }
                FieldControl::Choice { radio } => {
                    put(buf, 1, *y, label_width, &field.label, label_style);
                    *y += 1;
                    let options = radio.options.len().max(1) as u16;
                    style_control(&mut field.control, theme, focused);
                    let area = Rect::new(3, *y, width.saturating_sub(3), options);
                    field.control.render(area, buf);
                    *y = y.saturating_add(options);
                }
                FieldControl::Multiline { .. } | FieldControl::Json { .. } => {
                    let label_text = if focused {
                        format!("{} {}", glyph("▸", ">", ascii), field.label)
                    } else {
                        format!("  {}", field.label)
                    };
                    put(
                        buf,
                        1,
                        *y,
                        width.saturating_sub(2),
                        &label_text,
                        label_style,
                    );
                    *y += 1;
                    let height = field.control.height(width.saturating_sub(4)).clamp(2, 6);
                    style_control(&mut field.control, theme, focused);
                    let area = Rect::new(2, *y, width.saturating_sub(2), height);
                    field.control.render(area, buf);
                    *y = y.saturating_add(height);
                }
                _ => {
                    let label_text = if focused {
                        format!("{} {}", glyph("▸", ">", ascii), field.label)
                    } else {
                        field.label.clone()
                    };
                    put(buf, 1, *y, label_width, &label_text, label_style);
                    style_control(&mut field.control, theme, focused);
                    let x = label_width.saturating_add(2);
                    let area = Rect::new(x, *y, width.saturating_sub(x), 1);
                    field.control.render(area, buf);
                    *y += 1;
                }
            }
            if let Some(error) = &field.error {
                put(
                    buf,
                    3,
                    *y,
                    width.saturating_sub(4),
                    &format!("! {error}"),
                    Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
                );
                *y += 1;
            }
            if let Some(help) = &field.help
                && focused
            {
                put(
                    buf,
                    3,
                    *y,
                    width.saturating_sub(4),
                    help,
                    Style::new().fg(theme.muted),
                );
                *y += 1;
            }
        }
        ViewNodeKind::Action => {
            let focused = matches!(focus, Some(FocusItem::Action(id)) if id == &node.id);
            let label = if title.is_empty() {
                node.id.clone()
            } else {
                title
            };
            let style = if focused {
                Style::new()
                    .fg(theme.surface)
                    .bg(theme.primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new()
                    .fg(theme.highlight)
                    .add_modifier(Modifier::BOLD)
            };
            let text = if focused {
                format!(" {} {} ", glyph("▸", ">", ascii), label)
            } else {
                format!("   {label} ")
            };
            put(buf, 1, *y, width.saturating_sub(2), &text, style);
            *y += 1;
        }
        ViewNodeKind::ReadOnly => {
            let label = if title.is_empty() {
                node.id.clone()
            } else {
                title
            };
            let text = format!("{label}: {}", value_text(&node.value));
            put(
                buf,
                2,
                *y,
                width.saturating_sub(4),
                &text,
                Style::new().fg(theme.fg),
            );
            *y += 1;
        }
        ViewNodeKind::Help => {
            let text = node
                .help
                .clone()
                .or_else(|| {
                    node.value
                        .as_ref()
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .or_else(|| node.title.clone())
                .or_else(|| node.label.clone())
                .unwrap_or_default();
            if !text.is_empty() {
                for line in wrap_text(&text, width.saturating_sub(4) as usize) {
                    put(
                        buf,
                        2,
                        *y,
                        width.saturating_sub(4),
                        &format!("i {line}"),
                        Style::new().fg(theme.muted),
                    );
                    *y += 1;
                }
            }
        }
        ViewNodeKind::Validation => {
            let text = node
                .value
                .as_ref()
                .map(value_text_ref)
                .filter(|text| !text.is_empty())
                .or_else(|| node.label.clone())
                .or_else(|| node.title.clone())
                .unwrap_or_default();
            for line in wrap_text(&text, width.saturating_sub(4) as usize) {
                put(
                    buf,
                    2,
                    *y,
                    width.saturating_sub(4),
                    &format!("! {line}"),
                    Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
                );
                *y += 1;
            }
        }
        ViewNodeKind::Confirmation => {
            let text = if title.is_empty() {
                "Confirmation required".to_owned()
            } else {
                title
            };
            put(
                buf,
                2,
                *y,
                width.saturating_sub(4),
                &format!("{} {}", glyph("?", "?", ascii), text),
                Style::new()
                    .fg(theme.warning[2])
                    .add_modifier(Modifier::BOLD),
            );
            *y += 1;
            draw_nodes(&node.children, page, theme, ascii, focus, width, buf, y);
        }
        ViewNodeKind::Summary => {
            if !title.is_empty() {
                put(
                    buf,
                    1,
                    *y,
                    width.saturating_sub(2),
                    &title,
                    Style::new()
                        .fg(theme.highlight)
                        .add_modifier(Modifier::BOLD),
                );
                *y += 1;
            }
            if let Some(value) = &node.value
                && !value.is_null()
            {
                for line in wrap_text(&value_text_ref(value), width.saturating_sub(4) as usize) {
                    put(
                        buf,
                        2,
                        *y,
                        width.saturating_sub(4),
                        &line,
                        Style::new().fg(theme.fg),
                    );
                    *y += 1;
                }
            }
            draw_nodes(&node.children, page, theme, ascii, focus, width, buf, y);
        }
        ViewNodeKind::List => {
            let items = list_items(node);
            if !title.is_empty() {
                put(
                    buf,
                    1,
                    *y,
                    width.saturating_sub(2),
                    &title,
                    Style::new()
                        .fg(theme.highlight)
                        .add_modifier(Modifier::BOLD),
                );
                *y += 1;
            }
            let list = GlamourList::new()
                .width(width.saturating_sub(4))
                .items(items.clone())
                .item_style(Style::new().fg(theme.fg))
                .enumerator_style(Style::new().fg(theme.primary));
            let height = items.len().max(1) as u16;
            let area = Rect::new(2, *y, width.saturating_sub(2), height);
            (&list).render(area, buf);
            *y += height;
        }
        ViewNodeKind::Table => {
            if !title.is_empty() {
                put(
                    buf,
                    1,
                    *y,
                    width.saturating_sub(2),
                    &title,
                    Style::new()
                        .fg(theme.highlight)
                        .add_modifier(Modifier::BOLD),
                );
                *y += 1;
            }
            let (headers, rows) = table_data(node);
            if headers.is_empty() && rows.is_empty() {
                draw_nodes(&node.children, page, theme, ascii, focus, width, buf, y);
                return;
            }
            let height = (headers.len() + rows.len() + 2).max(2) as u16;
            let table_width = width.saturating_sub(4).max(10);
            let table = GlamourTable::new()
                .headers(headers)
                .rows(rows)
                .width(table_width)
                .height(height)
                .border_top(false)
                .border_bottom(false)
                .border_left(false)
                .border_right(false)
                .border_header(false)
                .border_column(false)
                .border_row(false)
                .base_style(Style::new().fg(theme.fg).bg(theme.surface))
                .style_fn(move |row, _| {
                    if row == -1 {
                        Style::new()
                            .fg(theme.primary)
                            .bg(theme.surface)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().fg(theme.fg).bg(theme.surface)
                    }
                });
            let area = Rect::new(2, *y, table_width, height);
            (&table).render(area, buf);
            *y += height;
        }
        ViewNodeKind::HierarchicalNavigation => {
            if !title.is_empty() {
                put(
                    buf,
                    1,
                    *y,
                    width.saturating_sub(2),
                    &title,
                    Style::new()
                        .fg(theme.highlight)
                        .add_modifier(Modifier::BOLD),
                );
                *y += 1;
            }
            let nodes = node
                .children
                .iter()
                .map(tree_node_from_view)
                .collect::<Vec<_>>();
            let tree = GlamourTree::new()
                .width(width.saturating_sub(4))
                .children(nodes)
                .enumerator(rounded_enumerator)
                .item_style(Style::new().fg(theme.fg))
                .enumerator_style(Style::new().fg(theme.divider))
                .indenter_style(Style::new().fg(theme.divider));
            let lines = tree.lines();
            for (offset, line) in lines.iter().enumerate() {
                let row = *y + offset as u16;
                if row >= max_y {
                    break;
                }
                buf.set_line(2, row, line, width.saturating_sub(2));
            }
            *y += lines.len() as u16;
        }
        ViewNodeKind::Progress => {
            let (percent, message) = progress_values(node.value.as_ref());
            let label = if title.is_empty() {
                "Progress".to_owned()
            } else {
                title
            };
            let line_text = if message.is_empty() {
                label.clone()
            } else {
                format!("{label}  {message}")
            };
            put(
                buf,
                2,
                *y,
                width.saturating_sub(4),
                &line_text,
                Style::new().fg(theme.fg),
            );
            *y += 1;
            if *y < max_y {
                draw_progress_bar(
                    buf,
                    Rect::new(2, *y, width.saturating_sub(4).max(8), 1),
                    theme,
                    percent,
                );
                *y += 1;
            }
        }
    }
}

fn draw_overlay(buf: &mut Buffer, area: Rect, app: &mut App) {
    let theme = app.theme;
    let ascii = app.ascii;
    if matches!(app.overlay, Some(Overlay::Help)) {
        let inner = overlay_panel(
            buf,
            area,
            area.width.min(86),
            area.height.min(18),
            "Help",
            theme,
            ascii,
        );
        render_full_help(buf, inner, app);
        return;
    }
    let Some(overlay) = app.overlay.as_mut() else {
        return;
    };
    match overlay {
        Overlay::Search(state) => {
            let inner = overlay_panel(
                buf,
                area,
                area.width.min(76),
                area.height.min(18),
                "Search",
                theme,
                ascii,
            );
            let lines = state.lines();
            for (offset, line) in lines.into_iter().take(inner.height as usize).enumerate() {
                buf.set_line(inner.x, inner.y + offset as u16, &line, inner.width);
            }
        }
        Overlay::Help => {}
        Overlay::Plan(plan_overlay) => {
            let inner = overlay_panel(
                buf,
                area,
                area.width.min(90),
                area.height.min(26),
                "Plan preview",
                theme,
                ascii,
            );
            let plan = &plan_overlay.plan;
            let mut y = inner.y;
            let bottom = inner.bottom();
            let line = |target: &mut Buffer, text: String, style: Style, y: &mut u16| {
                if *y < bottom {
                    put(target, inner.x, *y, inner.width, &text, style);
                    *y += 1;
                }
            };
            line(
                buf,
                format!(
                    "plan {}   semantics {}   expires {}",
                    plan.plan_id,
                    format!("{:?}", plan.semantics).to_lowercase(),
                    plan.expires
                ),
                Style::new().fg(theme.muted),
                &mut y,
            );
            line(
                buf,
                format!("targets: {}", plan.targets.join(", ")),
                Style::new().fg(theme.fg),
                &mut y,
            );
            for warning in &plan.warnings {
                line(
                    buf,
                    format!("warning: {warning}"),
                    Style::new().fg(theme.warning[2]),
                    &mut y,
                );
            }
            for step in &plan.steps {
                line(
                    buf,
                    format!(
                        "step {}  {} {} {}  [{}]",
                        step.step_id,
                        step.owner,
                        step.action,
                        step.target,
                        format!("{:?}", step.semantics).to_lowercase()
                    ),
                    Style::new().fg(theme.fg),
                    &mut y,
                );
            }
            for diff in &plan.diff {
                if y >= bottom {
                    break;
                }
                let before = diff.before.as_ref().map(pretty_value).unwrap_or_default();
                let after = diff.after.as_ref().map(pretty_value).unwrap_or_default();
                let field = diff.field.clone().unwrap_or_else(|| diff.target.clone());
                let model = DiffModel::from_contents(before, after)
                    .file_name(format!("{} {} ({})", diff.action, diff.target, field))
                    .unified()
                    .width(inner.width as usize);
                for line in model.view() {
                    if y >= bottom.saturating_sub(1) {
                        break;
                    }
                    buf.set_line(inner.x, y, &line, inner.width);
                    y += 1;
                }
            }
            line(
                buf,
                "Enter/a apply   ·   Esc cancel".to_owned(),
                Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
                &mut y,
            );
        }
        Overlay::TransactionDetail(summary) => {
            let inner = overlay_panel(
                buf,
                area,
                area.width.min(80),
                area.height.min(22),
                "Transaction",
                theme,
                ascii,
            );
            let mut y = inner.y;
            let bottom = inner.bottom();
            let line = |target: &mut Buffer, text: String, style: Style, y: &mut u16| {
                if *y < bottom {
                    put(target, inner.x, *y, inner.width, &text, style);
                    *y += 1;
                }
            };
            line(
                buf,
                format!("id: {}", summary.transaction_id),
                Style::new().fg(theme.fg),
                &mut y,
            );
            line(
                buf,
                format!(
                    "state: {}   semantics: {}",
                    format!("{:?}", summary.state).to_lowercase(),
                    format!("{:?}", summary.semantics).to_lowercase()
                ),
                Style::new().fg(state_color(summary.state, theme)),
                &mut y,
            );
            line(
                buf,
                format!(
                    "classes: {}   principal: {}",
                    summary.classes.join(", "),
                    summary.principal
                ),
                Style::new().fg(theme.muted),
                &mut y,
            );
            if let Some(deadline) = &summary.confirmation_deadline {
                line(
                    buf,
                    format!("confirmation deadline: {deadline}"),
                    Style::new().fg(theme.warning[2]),
                    &mut y,
                );
            }
            if let Some(rollback) = &summary.rollback {
                let text = if rollback.available {
                    format!(
                        "rollback: available ({})",
                        format!("{:?}", rollback.semantics).to_lowercase()
                    )
                } else {
                    "rollback: not available".to_owned()
                };
                line(buf, text, Style::new().fg(theme.muted), &mut y);
            }
            if let Some(recovery) = &summary.recovery
                && recovery.required
            {
                line(
                    buf,
                    format!(
                        "recovery required: {}",
                        recovery
                            .message
                            .as_deref()
                            .unwrap_or("operator action needed")
                    ),
                    Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
                    &mut y,
                );
            }
            for step in &summary.steps {
                line(
                    buf,
                    format!(
                        "  {} {} {} [{}] {}",
                        step.step_id,
                        step.owner,
                        step.target,
                        format!("{:?}", step.status).to_lowercase(),
                        format!("{:?}", step.semantics).to_lowercase()
                    ),
                    Style::new().fg(theme.fg),
                    &mut y,
                );
            }
            let mut hints = Vec::new();
            if summary.state == TransactionState::AwaitingConfirmation {
                hints.push("c confirm");
            }
            if summary
                .rollback
                .as_ref()
                .is_some_and(|rollback| rollback.available)
            {
                hints.push("r rollback");
            }
            hints.push("Esc close");
            line(
                buf,
                hints.join("   ·   "),
                Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
                &mut y,
            );
        }
        Overlay::Transactions(list) => {
            let inner = overlay_panel(
                buf,
                area,
                area.width.min(84),
                area.height.min(20),
                "Transactions",
                theme,
                ascii,
            );
            draw_transactions_list(buf, inner, list, theme);
        }
        Overlay::OperationDetail(status) => {
            let inner = overlay_panel(
                buf,
                area,
                area.width.min(78),
                area.height.min(18),
                "Operation",
                theme,
                ascii,
            );
            let mut y = inner.y;
            let bottom = inner.bottom();
            let line = |target: &mut Buffer, text: String, style: Style, y: &mut u16| {
                if *y < bottom {
                    put(target, inner.x, *y, inner.width, &text, style);
                    *y += 1;
                }
            };
            line(
                buf,
                format!(
                    "id: {}   kind: {}   owner: {}",
                    status.id, status.kind, status.owner
                ),
                Style::new().fg(theme.fg),
                &mut y,
            );
            line(
                buf,
                format!(
                    "state: {}   cancellable: {}",
                    format!("{:?}", status.state).to_lowercase(),
                    status.cancellable
                ),
                Style::new().fg(operation_color(status.state, theme)),
                &mut y,
            );
            let percent = if status.progress.total > 0 {
                status.progress.done as f64 / status.progress.total as f64
            } else {
                0.0
            };
            let message = status
                .progress
                .message
                .clone()
                .unwrap_or_else(|| status.progress.unit.clone());
            line(
                buf,
                format!(
                    "{}/{} {}   {}",
                    status.progress.done, status.progress.total, status.progress.unit, message
                ),
                Style::new().fg(theme.muted),
                &mut y,
            );
            if y < bottom {
                draw_progress_bar(
                    buf,
                    Rect::new(inner.x, y, inner.width.max(10), 1),
                    theme,
                    percent,
                );
                y += 1;
            }
            if let Some(error) = &status.error {
                line(
                    buf,
                    format!("error {}: {}", error.code, error.message),
                    Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
                    &mut y,
                );
            }
            if let Some(result) = &status.result {
                for text in pretty_value(result).lines().take(3) {
                    line(buf, text.to_owned(), Style::new().fg(theme.muted), &mut y);
                }
            }
            line(
                buf,
                if status.cancellable {
                    "x cancel   ·   r refresh   ·   Esc close".to_owned()
                } else {
                    "r refresh   ·   Esc close".to_owned()
                },
                Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
                &mut y,
            );
        }
        Overlay::Operations(list) => {
            let inner = overlay_panel(
                buf,
                area,
                area.width.min(84),
                area.height.min(20),
                "Operations",
                theme,
                ascii,
            );
            draw_operations_list(buf, inner, list, theme);
        }
        Overlay::Capabilities(picker) => {
            let inner = overlay_panel(
                buf,
                area,
                area.width.min(84),
                area.height.min(20),
                "Capabilities",
                theme,
                ascii,
            );
            draw_capabilities_picker(buf, inner, picker, theme);
        }
        Overlay::Schema(state) => {
            let inner = overlay_panel(
                buf,
                area,
                area.width.min(80),
                area.height.min(22),
                "Form",
                theme,
                ascii,
            );
            draw_schema_form(buf, inner, state, theme, ascii);
        }
        Overlay::Result { title, body } => {
            let inner = overlay_panel(
                buf,
                area,
                area.width.min(84),
                area.height.min(22),
                title,
                theme,
                ascii,
            );
            for (offset, line) in body
                .lines()
                .take(inner.height.saturating_sub(1) as usize)
                .enumerate()
            {
                put(
                    buf,
                    inner.x,
                    inner.y + offset as u16,
                    inner.width,
                    line,
                    Style::new().fg(theme.fg),
                );
            }
            if inner.height > 0 {
                put(
                    buf,
                    inner.x,
                    inner.bottom() - 1,
                    inner.width,
                    "Esc close",
                    Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
                );
            }
        }
    }
}

fn draw_transactions_list(
    buf: &mut Buffer,
    area: Rect,
    list: &TransactionListState,
    theme: DashboardTheme,
) {
    if list.transactions.is_empty() {
        put(
            buf,
            area.x,
            area.y,
            area.width,
            "No transactions recorded",
            Style::new().fg(theme.muted),
        );
        return;
    }
    let visible = area.height.saturating_sub(1).max(1) as usize;
    let start = if list.selected >= visible {
        list.selected + 1 - visible
    } else {
        0
    };
    for (row, tx) in list
        .transactions
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
    {
        let selected = row == list.selected;
        let line = format!(
            "{}  {:<22} {:<14} {}",
            if selected { ">" } else { " " },
            tx.transaction_id,
            format!("{:?}", tx.state).to_lowercase(),
            format!("{:?}", tx.semantics).to_lowercase()
        );
        let style = if selected {
            Style::new()
                .fg(theme.fg)
                .bg(theme.selected)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(theme.fg)
        };
        put(
            buf,
            area.x,
            area.y + (row - start) as u16,
            area.width,
            &line,
            style,
        );
    }
    put(
        buf,
        area.x,
        area.bottom() - 1,
        area.width,
        "↑/↓ select   Enter details   c confirm   r rollback   Esc close",
        Style::new().fg(theme.primary),
    );
}

fn draw_operations_list(
    buf: &mut Buffer,
    area: Rect,
    list: &OperationListState,
    theme: DashboardTheme,
) {
    if list.operations.is_empty() {
        put(
            buf,
            area.x,
            area.y,
            area.width,
            "No operations recorded",
            Style::new().fg(theme.muted),
        );
        return;
    }
    let visible = area.height.saturating_sub(1).max(1) as usize;
    let start = if list.selected >= visible {
        list.selected + 1 - visible
    } else {
        0
    };
    for (row, op) in list.operations.iter().enumerate().skip(start).take(visible) {
        let selected = row == list.selected;
        let progress = if op.progress.total > 0 {
            format!(
                "{}/{} {}",
                op.progress.done, op.progress.total, op.progress.unit
            )
        } else {
            op.progress.unit.clone()
        };
        let line = format!(
            "{}  {}  {:<12} {:<14} {}",
            if selected { ">" } else { " " },
            op.id,
            op.kind,
            format!("{:?}", op.state).to_lowercase(),
            progress
        );
        let style = if selected {
            Style::new()
                .fg(theme.fg)
                .bg(theme.selected)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(theme.fg)
        };
        put(
            buf,
            area.x,
            area.y + (row - start) as u16,
            area.width,
            &line,
            style,
        );
    }
    put(
        buf,
        area.x,
        area.bottom() - 1,
        area.width,
        "↑/↓ select   Enter details   x cancel   Esc close",
        Style::new().fg(theme.primary),
    );
}

fn draw_capabilities_picker(
    buf: &mut Buffer,
    area: Rect,
    picker: &CapabilityPickerState,
    theme: DashboardTheme,
) {
    let visible = area.height.saturating_sub(1).max(1) as usize;
    let start = if picker.selected >= visible {
        picker.selected + 1 - visible
    } else {
        0
    };
    for (row, capability) in picker
        .capabilities
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
    {
        let selected = row == picker.selected;
        let line = format!(
            "{}  {:<24} {:<9} {}",
            if selected { ">" } else { " " },
            capability.id,
            kind_name(capability.kind),
            capability.summary
        );
        let style = if selected {
            Style::new()
                .fg(theme.fg)
                .bg(theme.selected)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(theme.fg)
        };
        put(
            buf,
            area.x,
            area.y + (row - start) as u16,
            area.width,
            &line,
            style,
        );
    }
    put(
        buf,
        area.x,
        area.bottom() - 1,
        area.width,
        "↑/↓ select   Enter open form   Esc close",
        Style::new().fg(theme.primary),
    );
}

fn draw_schema_form(
    buf: &mut Buffer,
    area: Rect,
    state: &mut SchemaOverlayState,
    theme: DashboardTheme,
    ascii: bool,
) {
    let mut y = area.y;
    let bottom = area.bottom();
    if !state.form.title.is_empty() && y < bottom {
        put(
            buf,
            area.x,
            y,
            area.width,
            &state.form.title,
            Style::new()
                .fg(theme.highlight)
                .add_modifier(Modifier::BOLD),
        );
        y += 1;
    }
    for index in 0..state.form.fields.len() {
        if y >= bottom.saturating_sub(1) {
            break;
        }
        let focused = state.focus == index;
        let field = &mut state.form.fields[index];
        draw_schema_field(
            buf, area.x, &mut y, area.width, field, focused, theme, ascii,
        );
        if y >= bottom.saturating_sub(1) {
            break;
        }
    }
    if y < bottom {
        let submit_focused = state.focus >= state.form.fields.len();
        let style = if submit_focused {
            Style::new()
                .fg(theme.surface)
                .bg(theme.primary)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new()
                .fg(theme.highlight)
                .add_modifier(Modifier::BOLD)
        };
        put(
            buf,
            area.x,
            y,
            area.width,
            if submit_focused {
                " ▸ Submit "
            } else {
                "   Submit "
            },
            style,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_schema_field(
    buf: &mut Buffer,
    x: u16,
    y: &mut u16,
    width: u16,
    field: &mut SchemaField,
    focused: bool,
    theme: DashboardTheme,
    ascii: bool,
) {
    let label_style = if focused {
        Style::new().fg(theme.primary).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(theme.muted)
    };
    let marker = if focused {
        format!("{} ", glyph("▸", ">", ascii))
    } else {
        "  ".to_owned()
    };
    let label = format!(
        "{marker}{}{}",
        field.title,
        if field.required { " *" } else { "" }
    );
    put(buf, x, *y, width, &label, label_style);
    *y += 1;
    if focused
        && *y < buf.area.height
        && let Some(description) = &field.description
    {
        put(
            buf,
            x + 3,
            *y,
            width.saturating_sub(4),
            description,
            Style::new().fg(theme.muted),
        );
        *y += 1;
    }
    let control_height = match field.control {
        FieldControl::Json { .. } | FieldControl::Multiline { .. } => {
            field.control.height(width.saturating_sub(4)).clamp(2, 5)
        }
        FieldControl::Choice { .. } => field.control.options().len().max(1) as u16,
        _ => 1,
    };
    style_control(&mut field.control, theme, focused);
    let control_area = Rect::new(
        x + 2,
        *y,
        width.saturating_sub(2),
        control_height.min(buf.area.height.saturating_sub(*y)),
    );
    field.control.render(control_area, buf);
    *y = y.saturating_add(control_height);
    if let Some(error) = &field.error {
        put(
            buf,
            x + 3,
            *y,
            width.saturating_sub(4),
            &format!("! {error}"),
            Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
        );
        *y += 1;
    }
}

fn overlay_panel(
    buf: &mut Buffer,
    area: Rect,
    width: u16,
    height: u16,
    title: &str,
    theme: DashboardTheme,
    ascii: bool,
) -> Rect {
    let rect = surface::centered_rect(area, width.max(4), height.max(3));
    let border = if ascii {
        Border::ascii()
    } else {
        Border::rounded()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border.into_border_set())
        .border_style(Style::new().fg(theme.processing[2]))
        .style(Style::new().fg(theme.fg).bg(theme.surface))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            Style::new()
                .fg(theme.highlight)
                .add_modifier(Modifier::BOLD),
        )));
    let inner = block.inner(rect);
    block.render(rect, buf);
    inner
}

fn draw_progress_bar(buf: &mut Buffer, area: Rect, theme: DashboardTheme, percent: f64) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut model = ProgressModel::new([
        progress::with_width(area.width as usize),
        progress::with_colors(vec![theme.processing[0], theme.processing[4]]),
    ]);
    model.full_style = Style::new().fg(theme.primary);
    model.empty_style = Style::new().fg(theme.divider);
    model.percentage_style = Style::new().fg(theme.fg);
    model.set_percent(percent.clamp(0.0, 1.0));
    let message = model.frame_msg();
    for _ in 0..512 {
        if !model.update(message) {
            break;
        }
    }
    model.render(area, buf);
}

fn style_control(control: &mut FieldControl, theme: DashboardTheme, focused: bool) {
    let text_state = |focused: bool| textinput::StyleState {
        text: Style::new().fg(theme.fg),
        placeholder: Style::new().fg(theme.muted),
        suggestion: Style::new().fg(theme.muted),
        prompt: Style::new().fg(if focused { theme.primary } else { theme.muted }),
    };
    let area_state = |focused: bool| textarea::StyleState {
        base: Style::new().fg(theme.fg).bg(theme.surface),
        text: Style::new().fg(theme.fg).bg(theme.surface),
        line_number: Style::new().fg(theme.muted),
        cursor_line_number: Style::new().fg(theme.primary),
        cursor_line: Style::new().fg(theme.fg).bg(theme.selected),
        end_of_buffer: Style::new().fg(theme.muted),
        placeholder: Style::new().fg(theme.muted),
        prompt: Style::new().fg(if focused { theme.primary } else { theme.muted }),
    };
    match control {
        FieldControl::Text { input } | FieldControl::Numeric { input } => {
            input.set_styles(textinput::Styles {
                focused: text_state(focused),
                blurred: text_state(false),
                cursor: textinput::CursorStyle {
                    style: Style::new().fg(theme.surface).bg(theme.primary),
                },
            });
        }
        FieldControl::Secret { .. } => {}
        FieldControl::Multiline { input } | FieldControl::Json { input } => {
            input.set_styles(textarea::Styles {
                focused: area_state(focused),
                blurred: area_state(false),
                cursor: textarea::CursorStyle {
                    style: Style::new().fg(theme.surface).bg(theme.primary),
                },
                search_match: Style::new().fg(theme.warning[2]),
                search_current: Style::new().fg(theme.surface).bg(theme.warning[2]),
            });
        }
        FieldControl::Boolean { checkbox } => {
            checkbox.style = Style::new().fg(theme.fg);
            checkbox.checked_style = Style::new().fg(theme.primary).add_modifier(Modifier::BOLD);
            checkbox.unchecked_style = Style::new().fg(theme.muted);
            checkbox.description_style = Style::new().fg(theme.muted);
        }
        FieldControl::Choice { radio } => {
            radio.style = Style::new().fg(theme.fg);
            radio.checked_style = Style::new().fg(theme.primary).add_modifier(Modifier::BOLD);
            radio.unchecked_style = Style::new().fg(theme.muted);
        }
    }
}

fn put(buf: &mut Buffer, x: u16, y: u16, width: u16, value: &str, style: Style) -> u16 {
    if width == 0 || !buf.area.contains(Position::new(x, y)) {
        return 0;
    }
    let (end, _) = buf.set_stringn(x, y, value, usize::from(width), style);
    end.saturating_sub(x)
}

fn value_text(value: &Option<Value>) -> String {
    value.as_ref().map(value_text_ref).unwrap_or_default()
}

fn value_text_ref(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn pretty_value(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(4);
    let mut lines = Vec::new();
    for raw in text.lines() {
        let mut current = String::new();
        let mut used = 0usize;
        for word in raw.split_whitespace() {
            let word_width = UnicodeWidthStr::width(word);
            if !current.is_empty() && used + 1 + word_width > width {
                lines.push(current);
                current = String::new();
                used = 0;
            }
            if !current.is_empty() {
                current.push(' ');
                used += 1;
            }
            if word_width > width {
                let mut chunk = String::new();
                let mut chunk_width = 0usize;
                for character in word.chars() {
                    let char_width = UnicodeWidthStr::width(character.to_string().as_str()).max(1);
                    if chunk_width + char_width > width && !chunk.is_empty() {
                        lines.push(std::mem::take(&mut chunk));
                        chunk_width = 0;
                    }
                    chunk.push(character);
                    chunk_width += char_width;
                }
                current.push_str(&chunk);
                used += chunk_width;
            } else {
                current.push_str(word);
                used += word_width;
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn list_items(node: &ViewNode) -> Vec<String> {
    match &node.value {
        Some(Value::Array(items)) => items.iter().map(value_text_ref).collect(),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(key, value)| format!("{key}: {}", value_text_ref(value)))
            .collect(),
        Some(Value::String(text)) if !text.is_empty() => vec![text.clone()],
        _ => node
            .children
            .iter()
            .map(|child| {
                child
                    .label
                    .clone()
                    .or_else(|| child.title.clone())
                    .unwrap_or_else(|| value_text(&child.value))
            })
            .collect(),
    }
}

fn table_data(node: &ViewNode) -> (Vec<String>, Vec<Vec<String>>) {
    let Some(Value::Array(items)) = &node.value else {
        return (Vec::new(), Vec::new());
    };
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut headers: Vec<String> = Vec::new();
    for item in items {
        match item {
            Value::Array(cells) => rows.push(cells.iter().map(value_text_ref).collect()),
            Value::Object(map) => {
                if headers.is_empty() {
                    headers = map.keys().cloned().collect();
                }
                rows.push(
                    headers
                        .iter()
                        .map(|key| map.get(key).map(value_text_ref).unwrap_or_default())
                        .collect(),
                );
            }
            other => rows.push(vec![value_text_ref(other)]),
        }
    }
    if headers.is_empty()
        && rows.len() > 1
        && rows.first().is_some_and(|row| {
            row.iter()
                .any(|cell| !cell.chars().all(|c| c.is_ascii_digit()))
        })
    {
        headers = rows.remove(0);
    }
    (headers, rows)
}

fn tree_node_from_view(node: &ViewNode) -> TreeNode {
    let label = node
        .label
        .clone()
        .or_else(|| node.title.clone())
        .unwrap_or_else(|| value_text(&node.value));
    let mut tree = TreeNode::new(label);
    for child in &node.children {
        tree.push(tree_node_from_view(child));
    }
    tree
}

fn progress_values(value: Option<&Value>) -> (f64, String) {
    let Some(value) = value else {
        return (0.0, String::new());
    };
    let done = value.get("done").and_then(Value::as_f64).unwrap_or(0.0);
    let total = value.get("total").and_then(Value::as_f64).unwrap_or(0.0);
    let percent = if total > 0.0 {
        (done / total).clamp(0.0, 1.0)
    } else {
        value
            .get("percent")
            .and_then(Value::as_f64)
            .map(|percent| {
                if percent > 1.0 {
                    percent / 100.0
                } else {
                    percent
                }
            })
            .unwrap_or(0.0)
            .clamp(0.0, 1.0)
    };
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    (percent, message)
}

fn kind_name(kind: raven_setup::catalog::CapabilityKind) -> &'static str {
    match kind {
        raven_setup::catalog::CapabilityKind::Query => "query",
        raven_setup::catalog::CapabilityKind::Mutation => "mutation",
        raven_setup::catalog::CapabilityKind::Operation => "operation",
    }
}

fn state_color(state: TransactionState, theme: DashboardTheme) -> ratatui::style::Color {
    match state {
        TransactionState::Committed => theme.success[2],
        TransactionState::AwaitingConfirmation => theme.warning[2],
        TransactionState::RecoveryRequired
        | TransactionState::Failed
        | TransactionState::TerminalFailed => theme.error[2],
        _ => theme.fg,
    }
}

fn operation_color(state: OperationState, theme: DashboardTheme) -> ratatui::style::Color {
    match state {
        OperationState::Succeeded => theme.success[2],
        OperationState::Failed | OperationState::RecoveryRequired => theme.error[2],
        OperationState::Cancelled => theme.warning[2],
        _ => theme.fg,
    }
}

#[cfg(test)]
#[path = "render_ut.rs"]
mod tests;
