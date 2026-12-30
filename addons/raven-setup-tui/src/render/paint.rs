// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeSet;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Scrollbar, ScrollbarOrientation, ScrollbarState, StatefulWidget, Widget,
};
use ratatui_glamour::{
    border::Border,
    color::{blend_1d, lerp_color, sample_gradient},
    list::List as GlamourList,
    rule, surface,
    tree::{Tree as GlamourTree, TreeNode, rounded_enumerator},
    widgets::{
        button::Model as Button,
        calendar::Focus as CalendarFocus,
        diff::Model as DiffModel,
        dropdown::Model as Dropdown,
        list::DefaultListItem,
        progress::{self, Model as ProgressModel},
        radiogroup::Orientation,
        textarea, textinput,
    },
};
use raven_setup::operation::OperationState;
use raven_setup::session::{View, ViewNode, ViewNodeKind};
use raven_setup::transaction::TransactionState;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use super::title::{help_groups, preview_title, render_help_keymap, render_title};
use crate::app::{
    App, ApplyAllEntry, ApplyAllFocus, ApplyAllRow, ApplyAllState, CapabilityPickerState,
    FocusItem, OperationListState, Overlay, PageState, QuitChoice, SchemaOverlayState, Screen,
    TransactionListState,
};
use crate::nav::{NavRowKind, Navigation, category_leaf_label, category_leaves};
use crate::theme::{DashboardTheme, glyph};
use crate::view::{
    Abilities, FieldControl, INLINE_ACTION_EXTENSION, OPTIONS_EXTENSION, ResultFormat,
    SPACING_EXTENSION, SchemaField, SelectionBinding, TABLE_FILL_EXTENSION, TABS_EXTENSION,
    TONE_EXTENSION, row_key, table_data,
};

const MIN_WIDTH: u16 = 80;
const MIN_HEIGHT: u16 = 20;

/// Draw the whole TUI into a buffer.
pub fn draw(area: Rect, buf: &mut Buffer, app: &mut App) {
    if area.is_empty() {
        return;
    }
    app.sync_theme_preview();
    let theme = app.theme;
    let ascii = app.ascii;
    buf.set_style(area, Style::new().fg(theme.fg).bg(theme.surface));
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        draw_too_small(buf, area, theme, ascii);
        return;
    }
    render_title(buf, Rect::new(area.x, area.y, area.width, 1), app);
    let body_height = area.height - 2;
    let body = Rect::new(area.x, area.y + 1, area.width, body_height);
    let help_area = Rect::new(area.x, area.bottom() - 1, area.width, 1);
    let dirty_keys = app.dirty_page_keys();
    let (nav_area, content_area) = body_layout(body);
    app.set_nav_viewport_height(nav_area.height.saturating_sub(2) as usize);

    {
        let App {
            navigation,
            nav_cursor,
            nav_scroll,
            screen,
            ..
        } = app;
        let nav_cursor = *nav_cursor;
        let nav_scroll = *nav_scroll;
        draw_nav(
            buf,
            nav_area,
            navigation,
            NavView {
                cursor: nav_cursor,
                scroll: nav_scroll,
            },
            &dirty_keys,
            theme,
            ascii,
        );
        match screen {
            Screen::Browser => {
                draw_browser_content(buf, content_area, navigation, nav_cursor, theme);
            }
            Screen::Page(page) => {
                draw_page(buf, content_area, body, page, theme, ascii);
            }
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

fn draw_too_small(buf: &mut Buffer, area: Rect, theme: DashboardTheme, ascii: bool) {
    buf.set_style(area, Style::new().fg(theme.fg).bg(theme.surface));
    let lines = [
        "Terminal is too small".to_owned(),
        String::new(),
        format!("Need at least {MIN_WIDTH}x{MIN_HEIGHT}"),
        format!("Current size {}x{}", area.width, area.height),
    ];
    if area.height < 8 || area.width < 32 {
        for (offset, line) in lines.iter().enumerate() {
            let y = area.y + area.height / 2 + offset as u16;
            if y < area.bottom() {
                put(
                    buf,
                    area.x + 1,
                    y,
                    area.width.saturating_sub(2),
                    line,
                    Style::new().fg(theme.fg),
                );
            }
        }
        return;
    }
    let width = area.width.saturating_sub(2).clamp(20, 48);
    let height = 8;
    let body = overlay_panel(buf, area, width, height, "Terminal", theme, ascii);
    for (offset, line) in lines.iter().enumerate() {
        if offset as u16 >= body.height {
            break;
        }
        let line_width = UnicodeWidthStr::width(line.as_str()) as u16;
        let x = body.x + body.width.saturating_sub(line_width) / 2;
        let style = if offset == 0 {
            Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD)
        } else if offset >= 2 {
            Style::new().fg(theme.muted)
        } else {
            Style::new().fg(theme.fg)
        };
        put(buf, x, body.y + offset as u16, body.width, line, style);
    }
}

// Reserve two cells inside the page for the focus marker and spacing.
// The remaining gutter is outside the renderer on both sides.
const PAGE_MARGIN: u16 = 3;
const PAGE_INSET: u16 = 2;

fn body_layout(body: Rect) -> (Rect, Rect) {
    let nav_width = (body.width / 4).clamp(26, 34);
    let nav = Rect::new(body.x, body.y, nav_width, body.height);
    let gutter = PAGE_MARGIN - PAGE_INSET;
    let content = Rect::new(
        body.x + nav_width + gutter,
        body.y,
        body.width.saturating_sub(nav_width + 2 * gutter),
        body.height,
    );
    (nav, content)
}

fn sidebar_surface(theme: DashboardTheme) -> Color {
    if theme.surface == Color::Reset || theme.fg == Color::Reset {
        Color::Reset
    } else {
        lerp_color(theme.surface, theme.fg, 0.06)
    }
}

fn nav_selection_surface(theme: DashboardTheme) -> Color {
    if theme.surface == Color::Reset || theme.fg == Color::Reset {
        Color::Reset
    } else {
        lerp_color(sidebar_surface(theme), theme.fg, 0.12)
    }
}

fn changed_field_surface_on(theme: DashboardTheme, surface: Color) -> Color {
    if surface == Color::Reset || theme.error[2] == Color::Reset {
        Color::Reset
    } else {
        lerp_color(surface, theme.error[2], 0.18)
    }
}

#[cfg(test)]
fn changed_field_surface(theme: DashboardTheme) -> Color {
    changed_field_surface_on(theme, theme.surface)
}

fn focused_field_surface_on(theme: DashboardTheme, surface: Color) -> Color {
    if surface == Color::Reset || theme.primary == Color::Reset {
        Color::Reset
    } else {
        lerp_color(surface, theme.primary, 0.16)
    }
}

#[cfg(test)]
fn focused_field_surface(theme: DashboardTheme) -> Color {
    focused_field_surface_on(theme, theme.surface)
}

#[derive(Clone, Copy)]
struct NavView {
    cursor: usize,
    scroll: usize,
}

fn draw_nav(
    buf: &mut Buffer,
    area: Rect,
    navigation: &Navigation,
    view: NavView,
    dirty_keys: &BTreeSet<(String, String)>,
    theme: DashboardTheme,
    ascii: bool,
) {
    let NavView { cursor, scroll } = view;
    if area.width < 4 || area.height == 0 {
        return;
    }
    let sidebar_bg = sidebar_surface(theme);
    let selection_bg = nav_selection_surface(theme);
    buf.set_style(area, Style::new().fg(theme.fg).bg(sidebar_bg));
    let inner = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    if inner.width == 0 {
        return;
    }
    if inner.height > 1 {
        put(
            buf,
            inner.x,
            inner.y + 1,
            inner.width,
            "RavenBSD",
            Style::new().fg(theme.divider),
        );
    }
    let body = Rect::new(
        inner.x,
        inner.y.saturating_add(2),
        inner.width,
        inner.height.saturating_sub(2),
    );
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
        .width(inner.width)
        .enumerator(enumerator)
        .indenter(indenter)
        .enumerator_style(Style::new().fg(theme.divider))
        .indenter_style(Style::new().fg(theme.divider))
        .item_style(Style::new().fg(theme.fg));
    for category in &navigation.categories {
        let mut category_node = TreeNode::new(category.title.clone());
        for leaf in category_leaves(category) {
            category_node.push(TreeNode::new(category_leaf_label(category, &leaf)));
        }
        tree.push(category_node);
    }
    let lines = tree.lines();
    let rows = navigation.rows();
    let dirty_rows: Vec<bool> = rows
        .iter()
        .map(|row| match &row.kind {
            NavRowKind::Page {
                category,
                class,
                page,
            } => navigation
                .categories
                .get(*category)
                .and_then(|category| category.classes.get(*class))
                .and_then(|class| {
                    class
                        .pages
                        .get(*page)
                        .map(|page| dirty_keys.contains(&(class.id.clone(), page.id.clone())))
                })
                .unwrap_or(false),
            _ => false,
        })
        .collect();
    let disabled_rows: Vec<bool> = rows.iter().map(|row| row.disabled).collect();
    let visible = body.height as usize;
    let start = if visible == 0 {
        0
    } else {
        scroll.min(lines.len().saturating_sub(visible))
    };
    if lines.is_empty() {
        if body.height > 0 {
            put(
                buf,
                body.x,
                body.y,
                body.width,
                "No modules discovered",
                Style::new().fg(theme.muted),
            );
        }
    } else {
        for (row, line) in lines.iter().enumerate().skip(start).take(visible) {
            let y = body.y + (row - start) as u16;
            let disabled = disabled_rows.get(row).copied().unwrap_or(false);
            let selected = row == cursor && !disabled;
            let dirty = dirty_rows.get(row).copied().unwrap_or(false);
            if disabled {
                let styled: Vec<Span<'static>> = line
                    .spans
                    .iter()
                    .map(|span| {
                        Span::styled(span.content.to_string(), span.style.fg(theme.divider))
                    })
                    .collect();
                buf.set_line(body.x, y, &Line::from(styled), body.width);
            } else if selected || dirty {
                let label_index = line
                    .spans
                    .iter()
                    .rposition(|span| !span.content.trim().is_empty())
                    .unwrap_or(0);
                let styled: Vec<Span<'static>> = line
                    .spans
                    .iter()
                    .enumerate()
                    .map(|(index, span)| {
                        if index >= label_index {
                            let foreground = if dirty { theme.error[2] } else { theme.fg };
                            let mut style =
                                Style::new().fg(foreground).add_modifier(Modifier::BOLD);
                            if selected {
                                style = style.bg(selection_bg);
                            }
                            Span::styled(span.content.to_string(), style)
                        } else {
                            Span::styled(span.content.to_string(), span.style)
                        }
                    })
                    .collect();
                buf.set_line(body.x, y, &Line::from(styled), body.width);
            } else {
                buf.set_line(body.x, y, line, body.width);
            }
        }
    }
    let track_area = Rect::new(area.right().saturating_sub(1), area.y, 1, area.height);
    let content_len = lines.len().max(visible).max(1);
    let mut state = ScrollbarState::new(content_len)
        .position(start)
        .viewport_content_length(visible.max(1));
    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .thumb_symbol(glyph("┃", "#", ascii))
        .track_symbol(Some(glyph("│", "|", ascii)))
        .begin_symbol(None)
        .end_symbol(None)
        .thumb_style(Style::new().fg(theme.primary).bg(sidebar_bg))
        .track_style(Style::new().fg(theme.divider).bg(sidebar_bg));
    StatefulWidget::render(scrollbar, track_area, buf, &mut state);
}

fn diamond_bullet(_siblings: &[TreeNode], _index: usize) -> String {
    "◆ ".to_owned()
}

fn list_lines(items: &[String], width: u16, theme: DashboardTheme) -> Vec<Line<'static>> {
    if items.is_empty() {
        return Vec::new();
    }
    let list = GlamourList::new()
        .width(width)
        .items(items.to_vec())
        .enumerator(diamond_bullet)
        .item_style(Style::new().fg(theme.fg))
        .enumerator_style(Style::new().fg(theme.primary));
    list.tree().lines()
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
    let area = Rect::new(
        area.x + PAGE_INSET,
        area.y,
        area.width - 2 * PAGE_INSET,
        area.height,
    );
    let rows = navigation.rows();
    let Some(row) = rows.get(cursor).cloned() else {
        put(
            buf,
            area.x,
            area.y + 1,
            area.width,
            "No modules discovered. Press r to refresh.",
            Style::new().fg(theme.muted),
        );
        return;
    };
    let preview_color = theme.muted;
    let mut title = preview_title(navigation, cursor);
    if title.is_empty() {
        title = row.label.clone();
    }
    rule::dashed_title(
        Rect::new(area.x - 1, area.y + 1, area.width + 2, 1),
        buf,
        &title,
        preview_color,
        preview_color,
        preview_color,
    );
    // `dashed_title` lerps its fill to RGB even when both ends are equal; keep
    // the preview rule on the exact same muted palette role as the footer hints.
    for x in area.x..area.right() {
        if let Some(cell) = buf.cell_mut((x, area.y + 1))
            && cell.symbol() == "/"
        {
            cell.set_fg(preview_color);
        }
    }
    let body = Rect::new(
        area.x,
        area.y + 3,
        area.width,
        area.height.saturating_sub(3),
    );
    if body.height == 0 {
        return;
    }
    let mut y = body.y;
    let bottom = body.bottom();
    let list_block = |buf: &mut Buffer, items: &[String], y: &mut u16| {
        let lines = list_lines(items, body.width, theme);
        if lines.is_empty() || *y >= bottom {
            return;
        }
        for (offset, line) in lines.iter().enumerate() {
            let row = *y + offset as u16;
            if row >= bottom {
                break;
            }
            buf.set_line(body.x, row, line, body.width);
        }
        *y = y.saturating_add(lines.len() as u16).min(bottom);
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
            let pages: Vec<String> = class_node
                .pages
                .iter()
                .map(|page| page.title.clone())
                .collect();
            list_block(buf, &pages, &mut y);
            if y < bottom {
                y += 1;
            }
            let caps: Vec<String> = class_node
                .capabilities
                .iter()
                .map(|capability| format!("{} - {}", capability.id, capability.summary))
                .collect();
            list_block(buf, &caps, &mut y);
        }
        NavRowKind::Category { category } => {
            let Some(category_node) = navigation.categories.get(category) else {
                return;
            };
            let lines =
                super::markdown::render(&category_node.description, body.width as usize, theme);
            for line in &lines {
                if y >= bottom {
                    break;
                }
                buf.set_line(body.x, y, line, body.width);
                y += 1;
            }
            if y < bottom {
                y += 1;
            }
            let leaves: Vec<String> = category_leaves(category_node)
                .iter()
                .map(|leaf| category_leaf_label(category_node, leaf))
                .collect();
            list_block(buf, &leaves, &mut y);
        }
        NavRowKind::Extension { id } => {
            put(
                buf,
                body.x,
                body.y,
                body.width,
                &format!("extension {id}"),
                Style::new().fg(theme.fg),
            );
        }
    }
}

fn page_label_width(view: &View, width: u16) -> u16 {
    fn walk(nodes: &[ViewNode], max: &mut usize) {
        for node in nodes {
            if matches!(
                node.kind,
                ViewNodeKind::Text
                    | ViewNodeKind::Secret
                    | ViewNodeKind::Numeric
                    | ViewNodeKind::Boolean
                    | ViewNodeKind::Choice
                    | ViewNodeKind::Multiline
                    | ViewNodeKind::ReadOnly
            ) && !node
                .extensions
                .contains_key(raven_setup::sdk::view::SLIDER_EXTENSION)
            {
                let label = node
                    .label
                    .as_deref()
                    .or(node.title.as_deref())
                    .unwrap_or("");
                *max = (*max).max(UnicodeWidthStr::width(label));
            }
            walk(&node.children, max);
        }
    }
    let mut max = 0usize;
    walk(&view.nodes, &mut max);
    let max = (max as u16).clamp(8, 22);
    max.min(width.saturating_sub(24).max(8))
}

fn has_section(nodes: &[ViewNode]) -> bool {
    nodes
        .iter()
        .any(|node| node.kind == ViewNodeKind::Section || has_section(&node.children))
}

fn count_nodes(nodes: &[ViewNode]) -> usize {
    nodes
        .iter()
        .map(|node| 1 + count_nodes(&node.children))
        .sum()
}

fn collect_actions(nodes: &[ViewNode], actions: &mut Vec<(String, String)>) {
    for node in nodes {
        if node.kind == ViewNodeKind::Action
            && !node.extensions.contains_key(INLINE_ACTION_EXTENSION)
        {
            let heading = node
                .title
                .clone()
                .or_else(|| node.label.clone())
                .unwrap_or_default();
            let heading = heading.trim();
            let label = if heading.is_empty() {
                node.id.clone()
            } else {
                heading.to_owned()
            };
            actions.push((node.id.clone(), label));
        }
        collect_actions(&node.children, actions);
    }
}

fn same_heading(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

struct PageRenderer<'a> {
    page: &'a mut PageState,
    buf: &'a mut Buffer,
    theme: DashboardTheme,
    ascii: bool,
    focus: Option<FocusItem>,
    width: u16,
    label_col: u16,
    slider_button_width: u16,
    control_x: u16,
    page_title: String,
    y: u16,
    started: bool,
    previous_kind: Option<ViewNodeKind>,
    previous_had_feedback: bool,
    current_had_feedback: bool,
    surface: Color,
    selection_row_y: Option<u16>,
    focus_row_y: Option<u16>,
    fill_to: u16,
}

impl<'a> PageRenderer<'a> {
    fn new(
        page: &'a mut PageState,
        buf: &'a mut Buffer,
        theme: DashboardTheme,
        ascii: bool,
        width: u16,
        surface: Color,
    ) -> Self {
        let label_col = page_label_width(&page.view, width);
        let slider_button_width = page
            .fields
            .values()
            .filter(|f| matches!(f.control, FieldControl::Slider { .. }))
            .map(|f| {
                button_width(
                    f.slider_action
                        .as_ref()
                        .map_or(&f.label, |(_, label)| label),
                )
            })
            .max()
            .unwrap_or(0);
        let control_x = 2 + label_col + 2;
        let page_title = page.title.clone();
        let focus = page.focusables.get(page.focus).cloned();
        Self {
            page,
            buf,
            theme,
            ascii,
            focus,
            width,
            label_col,
            slider_button_width,
            control_x,
            page_title,
            y: 0,
            started: false,
            previous_kind: None,
            previous_had_feedback: false,
            current_had_feedback: false,
            surface,
            selection_row_y: None,
            focus_row_y: None,
            fill_to: 0,
        }
    }

    fn begin_block(&mut self) {
        if self.started {
            self.y = self.y.saturating_add(1);
        }
        self.started = true;
    }

    fn is_tight_row_kind(kind: ViewNodeKind) -> bool {
        matches!(
            kind,
            ViewNodeKind::Text
                | ViewNodeKind::Secret
                | ViewNodeKind::Numeric
                | ViewNodeKind::Boolean
                | ViewNodeKind::Choice
                | ViewNodeKind::Multiline
                | ViewNodeKind::ReadOnly
        )
    }

    fn begin_node(&mut self, node: &ViewNode) {
        let compact = node
            .extensions
            .get(SPACING_EXTENSION)
            .and_then(Value::as_str)
            .is_some_and(|spacing| spacing == "compact");
        let tight_group = Self::is_tight_row_kind(node.kind)
            && self.previous_kind.is_some_and(Self::is_tight_row_kind);
        if self.previous_had_feedback {
            self.begin_block();
        } else if compact || tight_group {
            self.started = true;
        } else {
            self.begin_block();
        }
    }

    fn heading_visible(&self, heading: &str, scope: &str) -> bool {
        !heading.trim().is_empty()
            && !same_heading(heading, &self.page_title)
            && !same_heading(heading, scope)
    }

    fn draw_heading(&mut self, heading: &str) {
        self.y = self.y.saturating_add(1);
        self.started = true;
        self.previous_kind = None;
        self.previous_had_feedback = false;
        self.current_had_feedback = false;
        let y = self.y;
        rule::dashed_title(
            // Glamour includes one space on either side of the rule.
            Rect::new(1, y, self.width.saturating_sub(2), 1),
            self.buf,
            heading,
            self.theme.highlight,
            self.theme.processing[4],
            self.theme.processing[0],
        );
        self.y = y.saturating_add(1);
    }

    fn draw_nodes(&mut self, nodes: &[ViewNode], scope: &str) {
        let mut index = 0;
        while index < nodes.len() {
            if Self::is_inline_action(&nodes[index]) {
                let start = index;
                while index < nodes.len() && Self::is_inline_action(&nodes[index]) {
                    index += 1;
                }
                self.draw_inline_action_bar(&nodes[start..index]);
                self.previous_kind = Some(ViewNodeKind::Action);
            } else {
                let node = &nodes[index];
                self.draw_node(node, scope);
                self.previous_kind = Some(node.kind);
                self.previous_had_feedback = self.current_had_feedback;
                self.current_had_feedback = false;
                index += 1;
            }
        }
    }

    fn draw_vertical_sliders(&mut self, node: &ViewNode, spec: &Value) {
        let count = node.children.len() as u16;
        if count == 0 {
            return;
        }
        let margin = spec["bottom_margin"]
            .as_u64()
            .unwrap_or(0)
            .min(u16::MAX as u64) as u16;
        let top = self.y.saturating_add(1);
        let available = self.fill_to.saturating_sub(top).saturating_sub(margin);
        let height = available
            .min(
                spec["height"]
                    .as_u64()
                    .unwrap_or(u16::MAX as u64)
                    .min(u16::MAX as u64) as u16,
            )
            .max(3);
        let axis = Rect::new(PAGE_INSET, top, 3, height);
        let x = axis.right() + 1;
        let width = self.width.saturating_sub(x + PAGE_INSET);
        let col = |i: u16| x + (u32::from(i) * u32::from(width) / u32::from(count)) as u16;
        for (i, child) in node.children.iter().enumerate() {
            let Some(field) = self.page.fields.get_mut(&child.id) else {
                continue;
            };
            let selected = matches!(&self.focus,Some(FocusItem::Field(id)) if id==&child.id);
            style_control(&mut field.control, self.theme, selected, self.surface);
            let FieldControl::Slider { slider } = &mut field.control else {
                continue;
            };
            slider.caption = field.label.clone();
            slider.set_thumb(if self.ascii { '*' } else { '━' });
            if selected {
                self.focus_row_y = Some(top);
                slider.thumb_style = Style::new()
                    .fg(self.theme.highlight)
                    .add_modifier(Modifier::BOLD);
                slider.value_style = slider.thumb_style;
            }
            if i == 0
                && let Ok((range, _)) = raven_setup::sdk::view::Slider::from_node(child)
            {
                slider.render_scale(
                    axis,
                    self.buf,
                    &[
                        (range.max, &format!("{:+}", range.max)),
                        (range.min, &range.min.to_string()),
                        (0, "0"),
                    ],
                );
                put(
                    self.buf,
                    axis.x,
                    axis.bottom() - 2,
                    axis.width,
                    spec["unit"].as_str().unwrap_or(""),
                    Style::new().fg(self.theme.muted),
                );
            }
            let left = col(i as u16);
            slider.render_vertical(
                Rect::new(left, top, col(i as u16 + 1) - left, height),
                self.buf,
            );
        }
        self.y = top + height;
    }

    fn is_inline_action(node: &ViewNode) -> bool {
        node.kind == ViewNodeKind::Action && node.extensions.contains_key(INLINE_ACTION_EXTENSION)
    }

    fn draw_inline_action_bar(&mut self, nodes: &[ViewNode]) {
        let theme = self.theme;
        self.begin_node(&nodes[0]);
        let y = self.y;
        let buttons: Vec<(&str, bool)> = nodes
            .iter()
            .map(|node| {
                let label = node
                    .title
                    .as_deref()
                    .or(node.label.as_deref())
                    .unwrap_or(&node.id);
                let focused = matches!(&self.focus, Some(FocusItem::Action(id)) if id == &node.id);
                (label, focused)
            })
            .collect();
        if buttons.iter().any(|(_, focused)| *focused) {
            self.focus_row_y = Some(y);
        }
        draw_left_button_row(
            self.buf,
            Rect::new(2, y, self.width.saturating_sub(4), 1),
            &buttons,
            theme,
        );
        self.y = y.saturating_add(1);
    }

    fn node_heading(node: &ViewNode) -> String {
        node.title
            .clone()
            .or_else(|| node.label.clone())
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    fn draw_node(&mut self, node: &ViewNode, scope: &str) {
        let theme = self.theme;
        let ascii = self.ascii;
        let width = self.width;
        let control_x = self.control_x;
        let control_w = width.saturating_sub(control_x + PAGE_INSET);
        let heading = Self::node_heading(node);
        match node.kind {
            ViewNodeKind::Section => {
                let title = if heading.is_empty() {
                    node.id.clone()
                } else {
                    heading.clone()
                };
                self.draw_heading(&title);
                self.draw_nodes(&node.children, &title);
            }
            ViewNodeKind::Form
                if node
                    .extensions
                    .contains_key(raven_setup::sdk::view::VERTICAL_SLIDERS_EXTENSION) =>
            {
                self.draw_vertical_sliders(
                    node,
                    &node.extensions[raven_setup::sdk::view::VERTICAL_SLIDERS_EXTENSION],
                );
            }
            ViewNodeKind::Form
            | ViewNodeKind::ActionBar
            | ViewNodeKind::Conditional
            | ViewNodeKind::Dialogs => {
                self.draw_nodes(&node.children, scope);
            }
            ViewNodeKind::Wizard => {
                let count = node.children.len();
                for (index, child) in node.children.iter().enumerate() {
                    if count > 1 {
                        let title = if Self::node_heading(child).is_empty() {
                            format!("Step {}", index + 1)
                        } else {
                            Self::node_heading(child)
                        };
                        self.draw_heading(&format!("Step {}/{}: {title}", index + 1, count));
                    }
                    self.draw_node(child, scope);
                }
            }
            ViewNodeKind::Text
            | ViewNodeKind::Secret
            | ViewNodeKind::Numeric
            | ViewNodeKind::Boolean
            | ViewNodeKind::Choice
            | ViewNodeKind::Multiline => {
                let focused = matches!(&self.focus, Some(FocusItem::Field(id)) if id == &node.id);
                if node.kind == ViewNodeKind::Choice && node.extensions.contains_key(TABS_EXTENSION)
                {
                    let labels: Vec<String> = node
                        .extensions
                        .get(OPTIONS_EXTENSION)
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    if labels.is_empty() {
                        return;
                    }
                    let active = node
                        .value
                        .as_ref()
                        .and_then(Value::as_str)
                        .and_then(|selected| labels.iter().position(|label| label == selected))
                        .unwrap_or(0)
                        .min(labels.len().saturating_sub(1));
                    self.begin_node(node);
                    let y = self.y;
                    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                    let border_style = Style::new().fg(theme.primary).bg(self.surface);
                    let label_style = Style::new().fg(theme.fg).bg(self.surface);
                    surface::render_classic_tabs_row(
                        self.buf,
                        Rect::new(2, y, self.width.saturating_sub(4).max(4), 3),
                        &label_refs,
                        active,
                        border_style,
                        label_style,
                        label_style,
                    );
                    self.y = y.saturating_add(3);
                    return;
                }
                let Some(label) = self
                    .page
                    .fields
                    .get(&node.id)
                    .map(|field| field.label.clone())
                else {
                    let label = if heading.is_empty() {
                        node.id.clone()
                    } else {
                        heading
                    };
                    self.begin_node(node);
                    let y = self.y;
                    put(
                        self.buf,
                        2,
                        y,
                        width.saturating_sub(4),
                        &format!("{label}: {}", value_text(&node.value)),
                        Style::new().fg(theme.fg),
                    );
                    self.y = y + 1;
                    return;
                };
                self.begin_node(node);
                let y = self.y;
                if focused {
                    self.focus_row_y = Some(y);
                }
                let mut compact_selector = false;
                let multiline_height = if matches!(
                    self.page.fields.get(&node.id).map(|field| &field.control),
                    Some(FieldControl::Multiline { .. } | FieldControl::Json { .. })
                ) {
                    self.page
                        .fields
                        .get(&node.id)
                        .map(|field| field.control.height(control_w).clamp(2, 6))
                        .unwrap_or(2)
                } else {
                    1
                };
                let mut height = 1u16;
                if let Some(field) = self.page.fields.get_mut(&node.id) {
                    if let FieldControl::Choice { radio } = &mut field.control {
                        if radio.options.len() > 3 {
                            let gap = 1usize;
                            let needed = radio
                                .options
                                .iter()
                                .enumerate()
                                .map(|(index, option)| {
                                    let gap_width = if index == 0 { 0 } else { gap };
                                    gap_width
                                        + radio.symbol_width
                                        + radio.label_gap
                                        + UnicodeWidthStr::width(option.as_str())
                                })
                                .sum::<usize>() as u16;
                            if needed <= control_w {
                                radio.orientation = Orientation::Horizontal;
                                radio.option_gap = gap;
                                height = 1;
                            } else {
                                radio.orientation = Orientation::Horizontal;
                                compact_selector = true;
                                height = 1;
                            }
                        } else {
                            let gap = 4usize;
                            let needed = radio
                                .options
                                .iter()
                                .enumerate()
                                .map(|(index, option)| {
                                    let gap_width = if index == 0 { 0 } else { gap };
                                    gap_width
                                        + radio.symbol_width
                                        + radio.label_gap
                                        + UnicodeWidthStr::width(option.as_str())
                                })
                                .sum::<usize>() as u16;
                            if needed <= control_w {
                                radio.orientation = Orientation::Horizontal;
                                radio.option_gap = gap;
                                height = 1;
                            } else {
                                radio.orientation = Orientation::Vertical;
                                height = radio.options.len().max(1) as u16;
                            }
                        }
                    } else if matches!(
                        field.control,
                        FieldControl::Multiline { .. } | FieldControl::Json { .. }
                    ) {
                        height = multiline_height;
                    } else if let FieldControl::ChoiceList { options, .. } = &field.control {
                        height = options.len().max(1) as u16;
                    } else if let FieldControl::Dropdown { options, open, .. } = &field.control {
                        height = 1 + if *open { options.len() as u16 } else { 0 };
                    }
                }
                let changed = self.page.field_changed(&node.id);
                let changed_bg = changed.then(|| changed_field_surface_on(theme, self.surface));
                let focus_bg = focused.then(|| focused_field_surface_on(theme, self.surface));
                let row_bg = changed_bg.or(focus_bg);
                if let Some(bg) = row_bg {
                    self.buf.set_style(
                        Rect::new(2, y, width.saturating_sub(4), height.max(1)),
                        Style::new().bg(bg),
                    );
                }
                if focused {
                    put(
                        self.buf,
                        0,
                        y,
                        1,
                        glyph("▸", ">", ascii),
                        Style::new().fg(theme.primary),
                    );
                }
                let label_style = if focused {
                    Style::new().fg(theme.primary).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(theme.muted)
                };
                let slider_row = self
                    .page
                    .fields
                    .get(&node.id)
                    .is_some_and(|field| matches!(field.control, FieldControl::Slider { .. }));
                if !slider_row {
                    put(self.buf, 2, y, self.label_col, &label, label_style);
                }
                if let Some(field) = self.page.fields.get_mut(&node.id) {
                    let field_bg = row_bg.unwrap_or(self.surface);
                    style_control(&mut field.control, theme, focused, field_bg);
                    let area = Rect::new(control_x, y, control_w, height);
                    if let FieldControl::Slider { slider } = &mut field.control {
                        let row = Rect::new(PAGE_INSET, y, width.saturating_sub(2 * PAGE_INSET), 1);
                        let button = self.slider_button_width.min(row.width.saturating_sub(10));
                        let track = row.width.saturating_sub(button + 2);
                        slider.set_thumb(if ascii { '*' } else { '┃' });
                        slider.render(Rect::new(row.x, y, track, 1), self.buf);
                        let button_area = Rect::new(row.right() - button, y, button, 1);
                        if let Some((id, caption)) = &field.slider_action {
                            let selected = matches!(&self.focus, Some(FocusItem::Action(action)) if action == id);
                            if selected {
                                self.focus_row_y = Some(y);
                            }
                            let caption = node
                                .children
                                .first()
                                .and_then(|n| {
                                    n.extensions
                                        .get(raven_setup::sdk::view::BUSY_CAPTION_EXTENSION)
                                })
                                .and_then(Value::as_str)
                                .unwrap_or(caption);
                            draw_button(self.buf, button_area, caption, selected, theme);
                        } else {
                            put(self.buf, button_area.x, y, button, &label, label_style);
                        }
                    } else if compact_selector
                        && let FieldControl::Choice { radio } = &field.control
                    {
                        draw_compact_choice(self.buf, area, radio, theme, ascii);
                    } else if let FieldControl::ChoiceList { options, selected } = &field.control {
                        draw_choice_list(
                            self.buf, area, options, *selected, theme, focused, field_bg, ascii,
                        );
                    } else if let FieldControl::Dropdown {
                        options,
                        selected,
                        highlight,
                        open,
                    } = &field.control
                    {
                        draw_dropdown(
                            self.buf, area, options, *selected, *highlight, *open, theme, focused,
                            field_bg, ascii,
                        );
                    } else {
                        field.control.render(area, self.buf);
                    }
                }
                let (error, help) = self
                    .page
                    .fields
                    .get(&node.id)
                    .map(|field| (field.error.clone(), field.help.clone()))
                    .unwrap_or((None, None));
                let mut extra = 0u16;
                if let Some(error) = error {
                    put(
                        self.buf,
                        control_x,
                        y + height + extra,
                        control_w,
                        &format!("! {error}"),
                        Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
                    );
                    extra += 1;
                }
                if let Some(help) = help {
                    for line in wrap_text(&help, control_w as usize) {
                        put(
                            self.buf,
                            control_x,
                            y + height + extra,
                            control_w,
                            &line,
                            Style::new().fg(theme.muted),
                        );
                        extra += 1;
                    }
                }
                self.current_had_feedback = extra > 0;
                self.y = y + height + extra;
            }
            ViewNodeKind::Action => {
                if Self::is_inline_action(node) {
                    let label = node
                        .title
                        .as_deref()
                        .or(node.label.as_deref())
                        .unwrap_or(&node.id);
                    let focused =
                        matches!(&self.focus, Some(FocusItem::Action(id)) if id == &node.id);
                    self.begin_node(node);
                    let y = self.y;
                    if focused {
                        self.focus_row_y = Some(y);
                    }
                    draw_button(
                        self.buf,
                        Rect::new(2, y, button_width(label), 1),
                        label,
                        focused,
                        theme,
                    );
                    self.y = y.saturating_add(1);
                }
            }
            ViewNodeKind::ReadOnly => {
                let label = if heading.is_empty() {
                    node.id.clone()
                } else {
                    heading
                };
                self.begin_node(node);
                let y = self.y;
                put(
                    self.buf,
                    2,
                    y,
                    self.label_col,
                    &label,
                    Style::new().fg(theme.muted),
                );
                let value_style = node
                    .extensions
                    .get(TONE_EXTENSION)
                    .and_then(Value::as_str)
                    .map(|tone| Style::new().fg(theme.semantic_color(tone)))
                    .unwrap_or_else(|| Style::new().fg(theme.fg));
                let value = value_text(&node.value);
                let lines = if value.is_empty() {
                    vec![String::new()]
                } else {
                    wrap_text(&value, control_w as usize)
                };
                for (offset, line) in lines.iter().enumerate() {
                    put(
                        self.buf,
                        control_x,
                        y + offset as u16,
                        control_w,
                        line,
                        value_style,
                    );
                }
                self.y = y + lines.len().max(1) as u16;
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
                if text.trim().is_empty() {
                    return;
                }
                self.begin_node(node);
                let y = self.y;
                let lines = wrap_text(&text, width.saturating_sub(4) as usize);
                for (offset, line) in lines.iter().enumerate() {
                    put(
                        self.buf,
                        2,
                        y + offset as u16,
                        width.saturating_sub(4),
                        line,
                        Style::new().fg(theme.muted),
                    );
                }
                self.y = y + lines.len() as u16;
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
                if text.trim().is_empty() {
                    return;
                }
                self.begin_node(node);
                let y = self.y;
                let lines = wrap_text(&text, width.saturating_sub(4) as usize);
                for (offset, line) in lines.iter().enumerate() {
                    put(
                        self.buf,
                        2,
                        y + offset as u16,
                        width.saturating_sub(4),
                        &format!("! {line}"),
                        Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
                    );
                }
                self.y = y + lines.len() as u16;
            }
            ViewNodeKind::Confirmation => {
                let text = if heading.is_empty() {
                    "Confirmation required".to_owned()
                } else {
                    heading
                };
                self.begin_node(node);
                let y = self.y;
                let lines = wrap_text(&text, width.saturating_sub(4) as usize);
                for (offset, line) in lines.iter().enumerate() {
                    put(
                        self.buf,
                        2,
                        y + offset as u16,
                        width.saturating_sub(4),
                        &format!("{} {line}", glyph("?", "?", ascii)),
                        Style::new()
                            .fg(theme.warning[2])
                            .add_modifier(Modifier::BOLD),
                    );
                }
                self.y = y + lines.len() as u16;
                self.draw_nodes(&node.children, scope);
            }
            ViewNodeKind::Summary => {
                let mut lines: Vec<(String, Style)> = Vec::new();
                if !heading.is_empty() && self.heading_visible(&heading, scope) {
                    lines.push((
                        heading,
                        Style::new()
                            .fg(theme.highlight)
                            .add_modifier(Modifier::BOLD),
                    ));
                }
                if let Some(value) = &node.value
                    && !value.is_null()
                {
                    for line in wrap_text(&value_text_ref(value), width.saturating_sub(4) as usize)
                    {
                        lines.push((line, Style::new().fg(theme.fg)));
                    }
                }
                if !lines.is_empty() {
                    self.begin_node(node);
                    let y = self.y;
                    for (offset, (line, style)) in lines.iter().enumerate() {
                        put(
                            self.buf,
                            2,
                            y + offset as u16,
                            width.saturating_sub(4),
                            line,
                            *style,
                        );
                    }
                    self.y = y + lines.len() as u16;
                }
                self.draw_nodes(&node.children, scope);
            }
            ViewNodeKind::List => {
                let items = list_items(node);
                let show_label = !heading.is_empty() && self.heading_visible(&heading, scope);
                self.begin_node(node);
                let y = self.y;
                let mut offset = 0u16;
                if show_label {
                    put(
                        self.buf,
                        2,
                        y,
                        width.saturating_sub(4),
                        &heading,
                        Style::new()
                            .fg(theme.highlight)
                            .add_modifier(Modifier::BOLD),
                    );
                    offset += 1;
                }
                let lines = list_lines(&items, width.saturating_sub(4), theme);
                if lines.is_empty() {
                    put(
                        self.buf,
                        2,
                        y + offset,
                        width.saturating_sub(4),
                        "(empty)",
                        Style::new().fg(theme.muted),
                    );
                    offset += 1;
                } else {
                    for (index, line) in lines.iter().enumerate() {
                        self.buf.set_line(
                            2,
                            y + offset + index as u16,
                            line,
                            width.saturating_sub(4),
                        );
                    }
                    offset += lines.len() as u16;
                }
                self.y = y + offset;
            }
            ViewNodeKind::Table => {
                self.draw_table(node, scope, &heading);
            }
            ViewNodeKind::HierarchicalNavigation => {
                let show_label = !heading.is_empty() && self.heading_visible(&heading, scope);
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
                self.begin_node(node);
                let y = self.y;
                let mut offset = 0u16;
                if show_label {
                    put(
                        self.buf,
                        2,
                        y,
                        width.saturating_sub(4),
                        &heading,
                        Style::new()
                            .fg(theme.highlight)
                            .add_modifier(Modifier::BOLD),
                    );
                    offset += 1;
                }
                for (index, line) in lines.iter().enumerate() {
                    self.buf
                        .set_line(2, y + offset + index as u16, line, width.saturating_sub(4));
                }
                self.y = y + offset + lines.len() as u16;
            }
            ViewNodeKind::Progress => {
                let (percent, message) = progress_values(node.value.as_ref());
                let label = if heading.is_empty() {
                    "Progress".to_owned()
                } else {
                    heading
                };
                self.begin_node(node);
                let y = self.y;
                let line_text = if message.is_empty() {
                    label
                } else {
                    format!("{label}  {message}")
                };
                put(
                    self.buf,
                    2,
                    y,
                    width.saturating_sub(4),
                    &line_text,
                    Style::new().fg(theme.fg),
                );
                draw_progress_bar(
                    self.buf,
                    Rect::new(2, y + 1, width.saturating_sub(4).max(8), 1),
                    theme,
                    percent,
                );
                self.y = y + 2;
            }
        }
    }
    fn draw_table(&mut self, node: &ViewNode, scope: &str, heading: &str) {
        let data = table_data(node);
        if data.headers.is_empty() && data.rows.is_empty() {
            self.draw_nodes(&node.children, scope);
            return;
        }
        let theme = self.theme;
        let width = self.width;
        let show_label = !heading.is_empty() && self.heading_visible(heading, scope);
        self.begin_node(node);
        let table_y = self.y;
        let mut y = table_y;
        if show_label {
            put(
                self.buf,
                2,
                y,
                width.saturating_sub(4),
                heading,
                Style::new()
                    .fg(theme.highlight)
                    .add_modifier(Modifier::BOLD),
            );
            y += 1;
        }
        let selection = SelectionBinding::from_node(node);
        let marker_width = if selection.is_some() { 2u16 } else { 0 };
        let total_width = width.saturating_sub(4);
        let columns_width = total_width.saturating_sub(marker_width);
        let selected = selection
            .as_ref()
            .and_then(|binding| binding.selected.as_deref());
        let key_column = selection
            .as_ref()
            .map(|binding| binding.key_column)
            .unwrap_or(0);
        let focused = matches!(&self.focus, Some(FocusItem::Selection(id)) if id == &node.id);
        let abilities = Abilities::from_node(node);
        let focused_column = if focused {
            let focus = self.page.grid_columns.get(&node.id).copied().unwrap_or(0);
            abilities
                .as_ref()
                .and_then(|abilities| abilities.focused_column(focus))
        } else {
            None
        };
        let columns = data
            .headers
            .len()
            .max(data.rows.iter().map(Vec::len).max().unwrap_or(0))
            .max(1);
        let mut widths = vec![1u16; columns];
        for (index, header) in data.headers.iter().enumerate() {
            widths[index] = widths[index].max(UnicodeWidthStr::width(header.text.as_str()) as u16);
        }
        for row in &data.rows {
            for (index, cell) in row.iter().enumerate().take(columns) {
                widths[index] =
                    widths[index].max(UnicodeWidthStr::width(cell.text.as_str()) as u16);
            }
        }
        let mut gap = 2u16;
        let total_of = |widths: &[u16], gap: u16| -> u16 {
            widths.iter().sum::<u16>() + gap.saturating_mul(columns.saturating_sub(1) as u16)
        };
        while total_of(&widths, gap) > columns_width {
            let Some((index, _)) = widths
                .iter()
                .enumerate()
                .filter(|(_, column)| **column > 1)
                .max_by_key(|(_, column)| **column)
            else {
                break;
            };
            widths[index] -= 1;
        }
        if total_of(&widths, gap) > columns_width && columns > 1 {
            gap = 0;
        }
        let column_x = |index: usize| -> u16 {
            let offset: u16 =
                widths.iter().take(index).sum::<u16>() + gap.saturating_mul(index as u16);
            2u16.saturating_add(marker_width).saturating_add(offset)
        };
        if !data.headers.is_empty() {
            put(
                self.buf,
                2,
                y,
                marker_width,
                "  ",
                Style::new().fg(theme.muted),
            );
            for (index, header) in data.headers.iter().enumerate().take(columns) {
                let mut header_style = Style::new()
                    .fg(theme.primary)
                    .bg(self.surface)
                    .add_modifier(Modifier::BOLD);
                if focused_column == Some(index) {
                    header_style = header_style.add_modifier(Modifier::UNDERLINED);
                }
                put(
                    self.buf,
                    column_x(index),
                    y,
                    widths[index],
                    &header.text,
                    header_style,
                );
            }
            y += 1;
        }
        if data.rows.is_empty() {
            put(
                self.buf,
                2,
                y,
                total_width,
                "(no matching rows)",
                Style::new().fg(theme.muted),
            );
            y += 1;
        } else {
            for (row_index, row) in data.rows.iter().enumerate() {
                let row_y = y + row_index as u16;
                let key = row_key(&data, row_index, key_column);
                let is_selected = selected.is_some_and(|selected| key.as_deref() == Some(selected));
                if is_selected && focused && self.selection_row_y.is_none() {
                    self.selection_row_y = Some(row_y);
                }
                let row_bg = if is_selected {
                    theme.selected
                } else {
                    self.surface
                };
                clear_rect(
                    self.buf,
                    Rect::new(2, row_y, total_width, 1),
                    Style::new().fg(theme.fg).bg(row_bg),
                );
                if is_selected {
                    put(
                        self.buf,
                        2,
                        row_y,
                        marker_width,
                        &format!("{} ", glyph("▸", ">", self.ascii)),
                        Style::new()
                            .fg(theme.primary)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD),
                    );
                }
                for (index, cell) in row.iter().enumerate().take(columns) {
                    let checkbox = abilities.as_ref().and_then(|abilities| {
                        abilities
                            .checkbox_column(index)
                            .map(|column| (column, abilities))
                    });
                    if let Some((column, _)) = checkbox {
                        let checked = cell.checked.unwrap_or(false);
                        let tone = if checked {
                            column.on_tone.as_str()
                        } else {
                            column.off_tone.as_str()
                        };
                        let color = theme.semantic_color(tone);
                        let symbol = if self.ascii {
                            if checked { "[x]" } else { "[ ]" }
                        } else if checked {
                            "☑"
                        } else {
                            "☐"
                        };
                        let focused_cell = is_selected && focused_column == Some(index);
                        let text = if focused_cell {
                            format!("{} {symbol}", glyph("▸", ">", self.ascii))
                        } else {
                            symbol.to_owned()
                        };
                        let mut style = Style::new()
                            .fg(color)
                            .bg(row_bg)
                            .add_modifier(Modifier::BOLD);
                        if focused_cell {
                            style = style.add_modifier(Modifier::UNDERLINED);
                        }
                        put(
                            self.buf,
                            column_x(index),
                            row_y,
                            widths[index],
                            &text,
                            style,
                        );
                        continue;
                    }
                    let color = cell
                        .tone
                        .as_deref()
                        .map(|tone| theme.semantic_color(tone))
                        .unwrap_or(theme.fg);
                    let mut style = Style::new().fg(color).bg(row_bg);
                    if is_selected {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    put(
                        self.buf,
                        column_x(index),
                        row_y,
                        widths[index],
                        &cell.text,
                        style,
                    );
                }
            }
            y = y.saturating_add(data.rows.len() as u16);
        }
        if !node.extensions.contains_key(TABLE_FILL_EXTENSION)
            && let Some(help) = node.help.as_deref()
        {
            for line in wrap_text(help, total_width.max(4) as usize) {
                put(
                    self.buf,
                    2,
                    y,
                    total_width,
                    &line,
                    Style::new().fg(theme.muted),
                );
                y = y.saturating_add(1);
            }
        }
        if node.extensions.contains_key(TABLE_FILL_EXTENSION) && self.fill_to > y {
            clear_rect(
                self.buf,
                Rect::new(2, y, total_width, self.fill_to - y),
                Style::new().fg(theme.fg).bg(self.surface),
            );
            y = self.fill_to;
        }
        self.y = y;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dropdown(
    buf: &mut Buffer,
    area: Rect,
    options: &[String],
    selected: usize,
    highlight: usize,
    open: bool,
    theme: DashboardTheme,
    focused: bool,
    field_bg: Color,
    ascii: bool,
) {
    if area.width == 0 || area.height == 0 || options.is_empty() {
        return;
    }
    let selected_text = options.get(selected).map(String::as_str).unwrap_or("");
    let line_style = Style::new()
        .fg(if focused { theme.primary } else { theme.fg })
        .bg(field_bg)
        .add_modifier(if focused {
            Modifier::BOLD
        } else {
            Modifier::empty()
        });
    let mut dropdown = Dropdown::new("", vec![DefaultListItem::new(selected_text, "")]);
    dropdown.width = Some(area.width);
    dropdown.icon = glyph("▼", "v", ascii).into();
    dropdown.styles.value = line_style.bg(if focused {
        theme.selected
    } else {
        theme.divider
    });
    dropdown.styles.icon = line_style;
    dropdown.render_field(Rect::new(area.x, area.y, area.width, 1), buf);
    if !open {
        return;
    }
    for (index, option) in options.iter().enumerate() {
        let y = area.y.saturating_add(1 + index as u16);
        if y >= area.bottom() {
            break;
        }
        let highlighted = index == highlight;
        let pointer = if highlighted {
            glyph("▸", ">", ascii)
        } else {
            " "
        };
        let style = Style::new()
            .fg(if highlighted { theme.primary } else { theme.fg })
            .bg(if highlighted {
                theme.selected
            } else {
                field_bg
            })
            .add_modifier(if highlighted {
                Modifier::BOLD
            } else {
                Modifier::empty()
            });
        clear_rect(
            buf,
            Rect::new(area.x, y, area.width, 1),
            Style::new().bg(style.bg.unwrap_or(field_bg)),
        );
        put(
            buf,
            area.x,
            y,
            area.width,
            &format!("{pointer} {option}"),
            style,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_choice_list(
    buf: &mut Buffer,
    area: Rect,
    options: &[String],
    selected: usize,
    theme: DashboardTheme,
    focused: bool,
    field_bg: Color,
    ascii: bool,
) {
    for (index, option) in options.iter().enumerate() {
        let y = area.y.saturating_add(index as u16);
        if y >= area.bottom() || area.width == 0 {
            break;
        }
        let is_selected = index == selected;
        let row_bg = if is_selected {
            theme.selected
        } else {
            field_bg
        };
        let pointer = if is_selected {
            glyph("▸", ">", ascii)
        } else {
            " "
        };
        let mut style = Style::new().fg(if is_selected || focused {
            theme.fg
        } else {
            theme.muted
        });
        style = style.bg(row_bg);
        if is_selected {
            style = style.add_modifier(Modifier::BOLD);
        }
        clear_rect(
            buf,
            Rect::new(area.x, y, area.width, 1),
            Style::new().bg(row_bg),
        );
        put(
            buf,
            area.x,
            y,
            area.width,
            &format!("{pointer} {option}"),
            style,
        );
    }
}

fn draw_compact_choice(
    buf: &mut Buffer,
    area: Rect,
    radio: &ratatui_glamour::widgets::radiogroup::Model,
    theme: DashboardTheme,
    ascii: bool,
) {
    let selected = radio
        .options
        .get(radio.selected)
        .cloned()
        .unwrap_or_default();
    let left = glyph("‹", "<", ascii);
    let right = glyph("›", ">", ascii);
    let text = format!(
        "{left} {selected} {right}  {}/{}",
        radio.selected + 1,
        radio.options.len()
    );
    put(
        buf,
        area.x,
        area.y,
        area.width,
        &text,
        Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
    );
}

fn draw_page(
    buf: &mut Buffer,
    area: Rect,
    overlay_area: Rect,
    page: &mut PageState,
    theme: DashboardTheme,
    ascii: bool,
) {
    if area.width < 8 || area.height == 0 {
        return;
    }
    let view = page.view.clone();
    let dialog = view
        .nodes
        .iter()
        .find(|node| node.kind == ViewNodeKind::Dialogs && !node.children.is_empty())
        .cloned();
    let page_nodes: Vec<ViewNode> = view
        .nodes
        .iter()
        .filter(|node| !(node.kind == ViewNodeKind::Dialogs && !node.children.is_empty()))
        .cloned()
        .collect();
    let mut actions = Vec::new();
    collect_actions(&page_nodes, &mut actions);
    let full_table = nodes_have_full_table(&page_nodes);
    let action_rows = if full_table { 0 } else { 3 };
    let body_height = area.height.saturating_sub(action_rows);
    if body_height == 0 {
        return;
    }
    let hint_lines: Vec<String> = if full_table {
        full_table_help(&page_nodes)
            .map(|help| wrap_text(help, area.width.saturating_sub(4).max(4) as usize))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let hint_block = if hint_lines.is_empty() {
        0u16
    } else {
        hint_lines.len() as u16 + 1
    };
    let table_height = body_height.saturating_sub(hint_block);
    let node_count = count_nodes(&page_nodes);
    let bound = (node_count * 20 + 128).clamp(64, 2048) as u16;
    let offscreen_height = bound.max(body_height + 48);
    let validation = page.validation.clone();
    let mut offscreen = Buffer::empty(Rect::new(0, 0, area.width, offscreen_height));
    offscreen.set_style(
        Rect::new(0, 0, area.width, offscreen_height),
        Style::new().fg(theme.fg).bg(theme.surface),
    );
    let mut renderer = PageRenderer::new(
        page,
        &mut offscreen,
        theme,
        ascii,
        area.width,
        theme.surface,
    );
    renderer.fill_to = table_height;
    let page_title = renderer.page_title.clone();
    if !has_section(&page_nodes) && !nodes_have_tabs(&page_nodes) {
        renderer.draw_heading(&page_title);
    }
    renderer.draw_nodes(&page_nodes, &page_title);
    if dialog.is_none() {
        append_validation(&mut renderer, &validation, area.width, theme);
    }
    let selection_row = renderer.selection_row_y;
    let focus_row = renderer.focus_row_y;
    let total = renderer.y.min(offscreen_height);
    drop(renderer);
    let visible = table_height as usize;
    let max_scroll = usize::from(total).saturating_sub(visible);
    if page.scroll > max_scroll {
        page.scroll = max_scroll;
    }
    let scroll_row = match page.focusables.get(page.focus) {
        Some(FocusItem::Selection(_)) => selection_row,
        Some(FocusItem::Field(_) | FocusItem::Action(_)) => focus_row,
        _ => None,
    };
    if let Some(row_y) = scroll_row {
        let row = usize::from(row_y);
        if row < page.scroll {
            page.scroll = row.saturating_sub(1);
        } else if row >= page.scroll.saturating_add(visible) {
            page.scroll = row.saturating_add(1).saturating_sub(visible);
        }
        page.scroll = page.scroll.min(max_scroll);
    }
    for row in 0..visible {
        let src_y = page.scroll + row;
        if src_y >= usize::from(total) {
            break;
        }
        for x in 0..area.width {
            let src = offscreen[(x, src_y as u16)].clone();
            if let Some(dst) = buf.cell_mut(Position::new(area.x + x, area.y + row as u16)) {
                *dst = src;
            }
        }
    }
    if usize::from(total) > visible {
        let track_area = Rect::new(area.right().saturating_sub(1), area.y, 1, body_height);
        let mut state = ScrollbarState::new(usize::from(total))
            .position(page.scroll)
            .viewport_content_length(visible.max(1));
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .thumb_symbol(glyph("┃", "#", ascii))
            .track_symbol(Some(glyph("│", "|", ascii)))
            .begin_symbol(None)
            .end_symbol(None)
            .thumb_style(Style::new().fg(theme.primary).bg(theme.surface))
            .track_style(Style::new().fg(theme.divider).bg(theme.surface));
        StatefulWidget::render(scrollbar, track_area, buf, &mut state);
    }
    if full_table && hint_block > 0 {
        clear_rect(
            buf,
            Rect::new(
                area.x,
                area.y.saturating_add(table_height),
                area.width,
                hint_block,
            ),
            Style::new().fg(theme.fg).bg(theme.surface),
        );
        for (offset, line) in hint_lines.iter().enumerate() {
            put(
                buf,
                area.x.saturating_add(2),
                area.y
                    .saturating_add(table_height)
                    .saturating_add(offset as u16),
                area.width.saturating_sub(4),
                line,
                Style::new().fg(theme.muted),
            );
        }
    }
    if action_rows > 0 {
        let bar_y = area.y.saturating_add(body_height);
        buf.set_style(
            Rect::new(area.x, bar_y, area.width, action_rows),
            Style::new().fg(theme.fg).bg(theme.surface),
        );
        let focused_action = match page.focusables.get(page.focus) {
            Some(FocusItem::Action(id)) => Some(id.as_str()),
            _ => None,
        };
        let discard_focused = matches!(page.focusables.get(page.focus), Some(FocusItem::Discard));
        let mut buttons: Vec<(&str, bool)> = actions
            .iter()
            .map(|(id, label)| (label.as_str(), focused_action == Some(id.as_str())))
            .collect();
        buttons.push(("Discard", discard_focused));
        draw_left_button_row(
            buf,
            Rect::new(
                area.x + PAGE_INSET,
                area.bottom().saturating_sub(2),
                area.width.saturating_sub(2 * PAGE_INSET),
                1,
            ),
            &buttons,
            theme,
        );
    }
    if let Some(dialog) = dialog.as_ref() {
        draw_page_dialog(buf, overlay_area, area.width, page, dialog, theme, ascii);
    }
}

fn append_validation(
    renderer: &mut PageRenderer<'_>,
    validation: &raven_setup::session::ValidationResult,
    width: u16,
    theme: DashboardTheme,
) {
    if validation.valid && validation.warnings.is_empty() {
        return;
    }
    renderer.begin_block();
    let y = renderer.y;
    let mut offset = 0u16;
    for issue in &validation.errors {
        let path = issue
            .path
            .as_deref()
            .map(|path| format!("{path}: "))
            .unwrap_or_default();
        put(
            renderer.buf,
            2,
            y.saturating_add(offset),
            width.saturating_sub(4),
            &format!("! {path}{}", issue.message),
            Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
        );
        offset = offset.saturating_add(1);
    }
    for issue in &validation.warnings {
        let path = issue
            .path
            .as_deref()
            .map(|path| format!("{path}: "))
            .unwrap_or_default();
        put(
            renderer.buf,
            2,
            y.saturating_add(offset),
            width.saturating_sub(4),
            &format!("! warning: {path}{}", issue.message),
            Style::new().fg(theme.warning[2]),
        );
        offset = offset.saturating_add(1);
    }
    renderer.y = y.saturating_add(offset);
}

fn draw_page_dialog(
    buf: &mut Buffer,
    area: Rect,
    content_width_hint: u16,
    page: &mut PageState,
    dialog: &ViewNode,
    theme: DashboardTheme,
    ascii: bool,
) {
    let width = content_width_hint
        .saturating_sub(4)
        .clamp(40, 90)
        .min(area.width);
    let content_width = width.saturating_sub(4).max(16);
    let offscreen_height = 2048u16;
    let surface = theme.overlay_surface();
    let mut offscreen = Buffer::empty(Rect::new(0, 0, content_width, offscreen_height));
    let validation = page.validation.clone();
    offscreen.set_style(
        Rect::new(0, 0, content_width, offscreen_height),
        Style::new().fg(theme.fg).bg(surface),
    );
    let title = dialog
        .title
        .clone()
        .or_else(|| dialog.label.clone())
        .unwrap_or_else(|| "Edit".to_owned());
    let mut renderer =
        PageRenderer::new(page, &mut offscreen, theme, ascii, content_width, surface);
    renderer.draw_nodes(&dialog.children, &title);
    append_validation(&mut renderer, &validation, content_width, theme);
    let selection_row = renderer.selection_row_y;
    let focus_row = renderer.focus_row_y;
    let total = renderer.y.min(offscreen_height);
    drop(renderer);
    let mut actions = Vec::new();
    collect_actions(&dialog.children, &mut actions);
    let button_space = if actions.is_empty() { 0u16 } else { 2u16 };
    let panel_height = total
        .saturating_add(button_space)
        .saturating_add(4)
        .clamp(8, area.height);
    let body = overlay_panel(buf, area, width, panel_height, &title, theme, ascii);
    if body.width == 0 || body.height == 0 {
        return;
    }
    let visible = body.height.saturating_sub(button_space) as usize;
    let max_scroll = usize::from(total).saturating_sub(visible);
    page.dialog_scroll = page.dialog_scroll.min(max_scroll);
    let scroll_row = match page.focusables.get(page.focus) {
        Some(FocusItem::Selection(_)) => selection_row,
        Some(FocusItem::Field(_)) => focus_row,
        _ => None,
    };
    if let Some(row_y) = scroll_row {
        let row = usize::from(row_y);
        if row < page.dialog_scroll {
            page.dialog_scroll = row.saturating_sub(1);
        } else if row >= page.dialog_scroll.saturating_add(visible) {
            page.dialog_scroll = row.saturating_add(1).saturating_sub(visible);
        }
        page.dialog_scroll = page.dialog_scroll.min(max_scroll);
    }
    for row in 0..visible {
        let src_y = page.dialog_scroll + row;
        if src_y >= usize::from(total) {
            break;
        }
        for x in 0..body.width.min(content_width) {
            let src = offscreen[(x, src_y as u16)].clone();
            if let Some(dst) = buf.cell_mut(Position::new(body.x + x, body.y + row as u16)) {
                *dst = src;
            }
        }
    }
    if usize::from(total) > visible && visible > 0 {
        let track_area = Rect::new(body.right().saturating_sub(1), body.y, 1, visible as u16);
        let mut state = ScrollbarState::new(usize::from(total))
            .position(page.dialog_scroll)
            .viewport_content_length(visible.max(1));
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .thumb_symbol(glyph("┃", "#", ascii))
            .track_symbol(Some(glyph("│", "|", ascii)))
            .begin_symbol(None)
            .end_symbol(None)
            .thumb_style(Style::new().fg(theme.primary).bg(surface))
            .track_style(Style::new().fg(theme.divider).bg(surface));
        StatefulWidget::render(scrollbar, track_area, buf, &mut state);
    }
    if !actions.is_empty() {
        let focused_action = match page.focusables.get(page.focus) {
            Some(FocusItem::Action(id)) => Some(id.as_str()),
            _ => None,
        };
        let buttons: Vec<(&str, bool)> = actions
            .iter()
            .map(|(id, label)| (label.as_str(), focused_action == Some(id.as_str())))
            .collect();
        draw_left_button_row(
            buf,
            Rect::new(body.x, body.bottom().saturating_sub(1), body.width, 1),
            &buttons,
            theme,
        );
    }
}

fn full_table_help(nodes: &[ViewNode]) -> Option<&str> {
    for node in nodes {
        if node.extensions.contains_key(TABLE_FILL_EXTENSION)
            && let Some(help) = node.help.as_deref()
        {
            return Some(help);
        }
        if let Some(help) = full_table_help(&node.children) {
            return Some(help);
        }
    }
    None
}

fn nodes_have_full_table(nodes: &[ViewNode]) -> bool {
    nodes.iter().any(|node| {
        node.extensions.contains_key(TABLE_FILL_EXTENSION) || nodes_have_full_table(&node.children)
    })
}

fn nodes_have_tabs(nodes: &[ViewNode]) -> bool {
    nodes
        .iter()
        .any(|node| node.extensions.contains_key(TABS_EXTENSION))
}

fn draw_overlay(buf: &mut Buffer, area: Rect, app: &mut App) {
    let theme = app.theme;
    let ascii = app.ascii;
    if matches!(app.overlay, Some(Overlay::Help)) {
        draw_help_overlay(buf, area, app);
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
        Overlay::ApplyAll(state) => {
            draw_apply_all_overlay(buf, area, state, theme, ascii);
        }
        Overlay::Quit {
            selected,
            dirty_pages,
        } => {
            draw_quit_dialog(buf, area, *selected, *dirty_pages, theme, ascii);
        }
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
        Overlay::Choice(state) => {
            let width = area.width.min(64);
            let height = area.height.min(20);
            let inner = overlay_panel(buf, area, width, height, &state.title, theme, ascii);
            if inner.width > 0 && inner.height > 0 {
                state.render(inner, buf);
            }
        }
        Overlay::Calendar(state) => {
            let width = area.width.min(62);
            let height = area.height.min(state.model.height().saturating_add(6));
            let inner = overlay_panel(buf, area, width, height, "Date & time", theme, ascii);
            if inner.width > 0 && inner.height > 0 {
                state.model.render(inner, buf);
                let buttons = [
                    ("OK", state.model.focus == CalendarFocus::Confirm),
                    ("Cancel", state.model.focus == CalendarFocus::Cancel),
                ];
                let gap = 3u16;
                let widths: Vec<u16> = buttons
                    .iter()
                    .map(|(label, _)| button_width(label))
                    .collect();
                let total_width =
                    widths.iter().sum::<u16>() + gap * buttons.len().saturating_sub(1) as u16;
                let button_y = inner
                    .y
                    .saturating_add(state.model.height())
                    .saturating_add(1);
                if button_y < inner.bottom() && total_width <= inner.width {
                    let mut x = inner.x + inner.width.saturating_sub(total_width) / 2;
                    for ((label, selected), width) in buttons.iter().zip(widths) {
                        draw_button(
                            buf,
                            Rect::new(x, button_y, width, 1),
                            label,
                            *selected,
                            theme,
                        );
                        x = x.saturating_add(width).saturating_add(gap);
                    }
                }
            }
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
        Overlay::Error { code, message } => {
            draw_error_dialog(buf, area, code, message, theme, ascii);
        }
        Overlay::Result {
            title,
            body,
            format,
            scroll,
        } => {
            let markdown = *format == ResultFormat::Markdown;
            let surface = theme.overlay_surface();
            let width = if markdown {
                area.width.saturating_sub(8).clamp(40, 88).min(area.width)
            } else {
                area.width.saturating_sub(8).clamp(36, 84).min(area.width)
            };
            let height = if markdown {
                area.height.saturating_sub(8).clamp(10, 22).min(area.height)
            } else {
                area.height.saturating_sub(6).clamp(10, 22).min(area.height)
            };
            let inner =
                overlay_panel_surface(buf, area, width, height, title, theme, ascii, surface);
            if inner.width == 0 || inner.height == 0 {
                return;
            }
            let visible = inner.height.saturating_sub(1) as usize;
            let (lines, footer) = if markdown {
                let lines = super::markdown::render(body, inner.width as usize, theme);
                (
                    lines,
                    format!(
                        "{} PgUp/PgDn scroll   ·   Esc close",
                        glyph("↑↓", "up/down", ascii)
                    ),
                )
            } else {
                let lines: Vec<Line<'static>> = body
                    .lines()
                    .map(|line| {
                        Line::from(Span::styled(line.to_owned(), Style::new().fg(theme.fg)))
                    })
                    .collect();
                (lines, "Esc close".to_owned())
            };
            let max_scroll = lines.len().saturating_sub(visible);
            *scroll = (*scroll).min(max_scroll);
            for (offset, line) in lines.iter().skip(*scroll).take(visible).enumerate() {
                let y = inner.y + offset as u16;
                clear_rect(
                    buf,
                    Rect::new(inner.x, y, inner.width, 1),
                    Style::new().fg(theme.fg).bg(surface),
                );
                let styled = Line::from(
                    line.spans
                        .iter()
                        .map(|span| {
                            Span::styled(span.content.clone().into_owned(), span.style.bg(surface))
                        })
                        .collect::<Vec<_>>(),
                );
                buf.set_line(inner.x, y, &styled, inner.width);
            }
            if max_scroll > 0 && visible > 0 {
                let track_area =
                    Rect::new(inner.right().saturating_sub(1), inner.y, 1, visible as u16);
                let mut state = ScrollbarState::new(lines.len())
                    .position(*scroll)
                    .viewport_content_length(visible.max(1));
                let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .thumb_symbol(glyph("┃", "#", ascii))
                    .track_symbol(Some(glyph("│", "|", ascii)))
                    .begin_symbol(None)
                    .end_symbol(None)
                    .thumb_style(Style::new().fg(theme.primary).bg(surface))
                    .track_style(Style::new().fg(theme.divider).bg(surface));
                StatefulWidget::render(scrollbar, track_area, buf, &mut state);
            }
            put(
                buf,
                inner.x,
                inner.bottom() - 1,
                inner.width,
                &footer,
                Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
            );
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
        "↑↓ navigate   Enter details   c confirm   r rollback   Esc close",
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
        "↑↓ navigate   Enter details   x cancel   Esc close",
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
        "↑↓ navigate   Enter open form   Esc close",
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
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut y = area.y;
    let fields_bottom = area.bottom().saturating_sub(3);
    if !state.form.title.is_empty() && y < fields_bottom {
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
        if y >= fields_bottom {
            break;
        }
        let focused = state.focus == index;
        let field = &mut state.form.fields[index];
        draw_schema_field(
            buf, area.x, &mut y, area.width, field, focused, theme, ascii,
        );
        if y >= fields_bottom {
            break;
        }
    }
    let submit_focused = state.focus >= state.form.fields.len();
    draw_left_button_row(
        buf,
        Rect::new(area.x, area.bottom().saturating_sub(2), area.width, 1),
        &[("Submit", submit_focused)],
        theme,
    );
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
        FieldControl::Choice { .. } | FieldControl::ChoiceList { .. } => {
            field.control.options().len().max(1) as u16
        }
        _ => 1,
    };
    let surface = theme.overlay_surface();
    let field_bg = if focused {
        focused_field_surface_on(theme, surface)
    } else {
        surface
    };
    style_control(&mut field.control, theme, focused, field_bg);
    let control_area = Rect::new(
        x + 2,
        *y,
        width.saturating_sub(2),
        control_height.min(buf.area.height.saturating_sub(*y)),
    );
    if focused {
        buf.set_style(control_area, Style::new().bg(field_bg));
    }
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

fn draw_error_dialog(
    buf: &mut Buffer,
    area: Rect,
    code: &str,
    message: &str,
    theme: DashboardTheme,
    ascii: bool,
) {
    let width = area.width.saturating_sub(4).clamp(40, 76);
    let body_width = width.saturating_sub(4).max(16) as usize;
    let lines = wrap_text(message, body_width);
    let height = (lines.len() as u16 + 6).clamp(8, area.height);
    let inner = overlay_panel(buf, area, width, height, "Error", theme, ascii);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let mut y = inner.y;
    let bottom = inner.bottom();
    if y < bottom {
        put(
            buf,
            inner.x,
            y,
            inner.width,
            code,
            Style::new().fg(theme.error[2]).add_modifier(Modifier::BOLD),
        );
        y += 1;
    }
    if y < bottom {
        y += 1;
    }
    for line in lines {
        if y >= bottom {
            break;
        }
        put(
            buf,
            inner.x,
            y,
            inner.width,
            &line,
            Style::new().fg(theme.fg),
        );
        y += 1;
    }
}

fn draw_apply_all_overlay(
    buf: &mut Buffer,
    area: Rect,
    state: &ApplyAllState,
    theme: DashboardTheme,
    ascii: bool,
) {
    let width = area.width.saturating_sub(4).clamp(48, 94);
    let height = area.height.min(26);
    let inner = overlay_panel(buf, area, width, height, "Apply all changes", theme, ascii);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let rows = state.visible_rows();
    let visible = inner.height.saturating_sub(3) as usize;
    if rows.is_empty() {
        put(
            buf,
            inner.x,
            inner.y,
            inner.width,
            "No pending changes",
            Style::new().fg(theme.muted),
        );
    }
    let start = if visible > 0 && state.selected >= visible {
        state.selected + 1 - visible
    } else {
        0
    };
    for (offset, row) in rows.iter().skip(start).take(visible).enumerate() {
        let y = inner.y + offset as u16;
        let selected = start + offset == state.selected;
        if selected {
            buf.set_style(
                Rect::new(inner.x, y, inner.width, 1),
                Style::new().bg(theme.selected),
            );
        }
        match *row {
            ApplyAllRow::Page { page } => {
                let info = &state.pages[page];
                let expanded = state.expanded.get(page).copied().unwrap_or(true);
                let marker = if expanded {
                    glyph("▾", "v", ascii)
                } else {
                    glyph("▸", ">", ascii)
                };
                let title = format!("{marker} {}", info.title);
                put(
                    buf,
                    inner.x,
                    y,
                    inner.width,
                    &title,
                    Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
                );
            }
            ApplyAllRow::Entry { page, entry } => {
                let info = &state.pages[page];
                match &info.entries[entry] {
                    ApplyAllEntry::Field {
                        label,
                        before,
                        after,
                    }
                    | ApplyAllEntry::Diff {
                        label,
                        before,
                        after,
                    } => {
                        let prefix = format!("  {label}: ");
                        let used = put(
                            buf,
                            inner.x,
                            y,
                            inner.width,
                            &prefix,
                            Style::new().fg(theme.muted),
                        );
                        let x = inner.x + used;
                        let width = inner.width.saturating_sub(used);
                        let arrow = glyph("→", "->", ascii);
                        put(
                            buf,
                            x,
                            y,
                            width,
                            &format!("{before} {arrow} {after}"),
                            Style::new().fg(theme.fg),
                        );
                    }
                    ApplyAllEntry::Warning(text) => {
                        let line = format!("  {} {text}", glyph("!", "!", ascii));
                        put(
                            buf,
                            inner.x,
                            y,
                            inner.width,
                            &line,
                            Style::new().fg(theme.warning[2]),
                        );
                    }
                }
            }
        }
    }
    draw_left_button_row(
        buf,
        Rect::new(inner.x, inner.bottom().saturating_sub(2), inner.width, 1),
        &[
            ("Apply", state.focus == ApplyAllFocus::Apply),
            ("Cancel", state.focus == ApplyAllFocus::Cancel),
        ],
        theme,
    );
}

fn draw_quit_dialog(
    buf: &mut Buffer,
    area: Rect,
    selected: QuitChoice,
    dirty_pages: usize,
    theme: DashboardTheme,
    ascii: bool,
) {
    let dirty = dirty_pages > 0;
    let width = 52.min(area.width);
    let height = (if dirty { 8 } else { 6 }).min(area.height);
    let modal = surface::centered_rect(area, width, height);
    if modal.width < 4 || modal.height < 4 {
        return;
    }
    let plain = theme.surface == Color::Reset;
    let bg = if plain { Color::Reset } else { theme.overlay };
    let fg = if plain { Color::Reset } else { theme.modal_fg };
    let stops = if plain {
        [Color::Reset; 5]
    } else {
        theme.quit_frame
    };
    let fill = Style::new().bg(bg).fg(fg);
    let inner = if ascii {
        render_ascii_gradient_panel(buf, modal, fill, &stops);
        Rect::new(
            modal.x + 1,
            modal.y + 1,
            modal.width.saturating_sub(2),
            modal.height.saturating_sub(2),
        )
    } else {
        surface::render_gradient_rounded_panel(buf, modal, fill, &stops)
    };
    if inner.width < 12 || inner.height < 2 {
        return;
    }

    let headline = "Are you sure you want to quit?";
    let colors = if plain {
        vec![Color::Reset; headline.chars().count()]
    } else {
        blend_1d(headline.chars().count(), &theme.quit_message)
    };
    let headline_y = inner.y + u16::from(inner.height >= 4);
    let headline_x = inner.x + inner.width.saturating_sub(headline.width() as u16) / 2;
    for (index, (character, color)) in headline.chars().zip(colors).enumerate() {
        let x = headline_x.saturating_add(index as u16);
        if x >= inner.right() {
            break;
        }
        put(
            buf,
            x,
            headline_y,
            1,
            character.encode_utf8(&mut [0; 4]),
            Style::new().fg(color).bg(bg).add_modifier(if plain {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
        );
    }

    if dirty && inner.height >= 4 {
        let warning = "! Quitting will discard all unapplied changes.";
        let warning_width = UnicodeWidthStr::width(warning) as u16;
        if warning_width <= inner.width {
            let x = inner.x + inner.width.saturating_sub(warning_width) / 2;
            put(
                buf,
                x,
                inner.y + 2,
                warning_width,
                warning,
                Style::new()
                    .fg(if plain { Color::Reset } else { theme.error[2] })
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            );
        }
    }

    let buttons: &[(&str, QuitChoice)] = if dirty {
        &[
            ("Yes", QuitChoice::Yes),
            ("No", QuitChoice::No),
            ("Apply", QuitChoice::Apply),
        ]
    } else {
        &[("Yes", QuitChoice::Yes), ("No", QuitChoice::No)]
    };
    let button_width = 9u16;
    let gap = 2u16;
    let total_width = button_width
        .saturating_mul(buttons.len() as u16)
        .saturating_add(gap.saturating_mul(buttons.len().saturating_sub(1) as u16));
    let buttons_x = inner.x + inner.width.saturating_sub(total_width) / 2;
    let buttons_y = inner.y + if dirty { 4 } else { 3 };
    if buttons_y < inner.bottom() && total_width <= inner.width {
        for (index, (label, choice)) in buttons.iter().enumerate() {
            let x = buttons_x
                .saturating_add((button_width.saturating_add(gap)).saturating_mul(index as u16));
            draw_quit_button(
                buf,
                Rect::new(x, buttons_y, button_width, 1),
                label,
                selected == *choice,
                plain,
                theme,
            );
        }
    }
}

fn draw_quit_button(
    buf: &mut Buffer,
    area: Rect,
    label: &str,
    selected: bool,
    plain: bool,
    theme: DashboardTheme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bg = if plain {
        Color::Reset
    } else if selected {
        theme.button_selected_bg
    } else {
        theme.button_unselected_bg
    };
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            put(buf, x, y, 1, " ", Style::new().bg(bg));
        }
    }
    let label_width = UnicodeWidthStr::width(label) as u16;
    let x = area.x + area.width.saturating_sub(label_width) / 2;
    let mut style = Style::new()
        .fg(if plain { Color::Reset } else { theme.button_fg })
        .bg(bg);
    if selected {
        style = if plain {
            style.add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            style.add_modifier(Modifier::UNDERLINED)
        };
    }
    put(buf, x, area.y, area.width, label, style);
}

fn render_ascii_gradient_panel(buf: &mut Buffer, area: Rect, fill: Style, stops: &[Color]) {
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            put(buf, x, y, 1, " ", fill);
        }
    }
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    if width < 2 || height < 2 {
        return;
    }
    let perimeter = 2 * (width + height) - 4;
    let mut index = 0usize;
    let mut draw = |x: u16, y: u16, symbol: char| {
        let t = if perimeter > 1 {
            index as f32 / (perimeter - 1) as f32
        } else {
            0.0
        };
        index += 1;
        let color = sample_gradient(stops, t);
        let mut encoded = [0u8; 4];
        put(
            buf,
            x,
            y,
            1,
            symbol.encode_utf8(&mut encoded),
            Style::new().fg(color).bg(fill.bg.unwrap_or(Color::Reset)),
        );
    };
    for x in 0..width {
        let symbol = if x == 0 || x + 1 == width { '+' } else { '-' };
        draw(area.x + x as u16, area.y, symbol);
    }
    for y in 1..height {
        let symbol = if y + 1 == height { '+' } else { '|' };
        draw(area.right() - 1, area.y + y as u16, symbol);
    }
    for x in (0..width - 1).rev() {
        let symbol = if x == 0 { '+' } else { '-' };
        draw(area.x + x as u16, area.bottom() - 1, symbol);
    }
    for y in (1..height - 1).rev() {
        draw(area.x, area.y + y as u16, '|');
    }
}

fn button_width(label: &str) -> u16 {
    (UnicodeWidthStr::width(label) as u16 + 4).max(9)
}

fn draw_left_button_row(
    buf: &mut Buffer,
    area: Rect,
    buttons: &[(&str, bool)],
    theme: DashboardTheme,
) {
    if area.width == 0 || area.height == 0 || buttons.is_empty() {
        return;
    }
    let mut widths: Vec<u16> = buttons
        .iter()
        .map(|(label, _)| button_width(label))
        .collect();
    if let Some(&longest) = widths.iter().max()
        && usize::from(longest + 1) * widths.len() <= usize::from(area.width) + 1
    {
        widths.fill(longest);
    }
    let labels_width = widths.iter().sum::<u16>();
    let mut gap = 3u16;
    while gap > 0
        && labels_width.saturating_add(gap.saturating_mul(buttons.len().saturating_sub(1) as u16))
            > area.width
    {
        gap -= 1;
    }
    let mut x = area.x;
    for ((label, selected), width) in buttons.iter().zip(widths) {
        if x >= area.right() {
            break;
        }
        let visible = width.min(area.right().saturating_sub(x));
        draw_button(
            buf,
            Rect::new(x, area.y, visible, 1),
            label,
            *selected,
            theme,
        );
        x = x.saturating_add(width).saturating_add(gap);
    }
}

fn draw_button(buf: &mut Buffer, area: Rect, label: &str, selected: bool, theme: DashboardTheme) {
    let style = if selected {
        if theme.surface == Color::Reset {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::new()
                .fg(theme.fg)
                .bg(theme.primary)
                .add_modifier(Modifier::BOLD)
        }
    } else if theme.surface == Color::Reset {
        Style::new()
    } else {
        Style::new().fg(theme.fg).bg(theme.divider)
    };
    let mut button = Button::new(label);
    button.focused = selected;
    if selected {
        button.focused_style = style;
    } else {
        button.style = style;
    }
    button.render(area, buf);
}

fn clear_rect(buf: &mut Buffer, area: Rect, style: Style) {
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            if let Some(cell) = buf.cell_mut(Position::new(x, y)) {
                cell.set_symbol(" ");
                cell.set_style(style);
            }
        }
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
    overlay_panel_surface(
        buf,
        area,
        width,
        height,
        title,
        theme,
        ascii,
        theme.overlay_surface(),
    )
}

#[allow(clippy::too_many_arguments)]
fn overlay_panel_surface(
    buf: &mut Buffer,
    area: Rect,
    width: u16,
    height: u16,
    title: &str,
    theme: DashboardTheme,
    ascii: bool,
    surface_color: Color,
) -> Rect {
    let width = width.max(12).min(area.width);
    let height = height.max(5).min(area.height);
    let rect = surface::centered_rect(area, width, height);
    let border = if ascii {
        Border::ascii()
    } else {
        Border::rounded()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border.into_border_set())
        .border_style(Style::new().fg(theme.popup_border))
        .style(Style::new().fg(theme.fg).bg(surface_color));
    let inner = block.inner(rect);
    block.render(rect, buf);
    clear_rect(buf, inner, Style::new().fg(theme.fg).bg(surface_color));
    if inner.height >= 2 && inner.width >= 4 {
        draw_dialog_title(
            buf,
            Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), 1),
            title,
            theme,
            ascii,
        );
    }
    Rect::new(
        inner.x + 1,
        inner.y.saturating_add(2),
        inner.width.saturating_sub(2),
        inner.height.saturating_sub(2),
    )
}

fn draw_dialog_title(
    buf: &mut Buffer,
    area: Rect,
    title: &str,
    theme: DashboardTheme,
    ascii: bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let title = format!("{title} ");
    let title_width = put(
        buf,
        area.x,
        area.y,
        area.width,
        &title,
        Style::new()
            .fg(theme.popup_border)
            .add_modifier(Modifier::BOLD),
    );
    let fill_start = area.x.saturating_add(title_width);
    let fill_end = area.right();
    let fill = fill_end.saturating_sub(fill_start);
    if fill == 0 {
        return;
    }
    let from = theme.popup_border;
    let to = theme.processing[0];
    let glyph_str = glyph("╱", "/", ascii);
    for index in 0..fill {
        let t = if fill > 1 {
            index as f32 / (fill - 1) as f32
        } else {
            1.0
        };
        put(
            buf,
            fill_start + index,
            area.y,
            1,
            glyph_str,
            Style::new().fg(crate::theme::title_gradient(from, to, t)),
        );
    }
}

fn draw_help_overlay(buf: &mut Buffer, area: Rect, app: &App) {
    let theme = app.theme;
    let ascii = app.ascii;
    let groups = help_groups(app);
    let max_width = area.width.saturating_sub(2).max(20);
    let width = max_width.min(88);
    let body_width = width.saturating_sub(4);
    let columns = body_width >= 80 && groups.len() > 1;
    let column_width = if columns {
        body_width.saturating_sub(2) / 2
    } else {
        body_width
    };
    let rendered: Vec<Vec<Line<'static>>> = groups
        .iter()
        .map(|(title, bindings)| help_group_lines(title, bindings, theme))
        .collect();
    let (left, right) = if columns {
        split_help_columns(rendered)
    } else {
        let mut lines = Vec::new();
        for group in rendered {
            if !lines.is_empty() {
                lines.push(blank_line());
            }
            lines.extend(group);
        }
        (lines, Vec::new())
    };
    let content_height = if columns {
        left.len().max(right.len())
    } else {
        left.len()
    };
    let max_height = area.height.max(8);
    let height = ((content_height + 2 + 4) as u16).min(max_height).max(8);
    let body = overlay_panel(buf, area, width, height, "Help", theme, ascii);
    if body.height < 2 || body.width == 0 {
        return;
    }
    let visible_height = body.height.saturating_sub(2) as usize;
    for (offset, line) in left.iter().take(visible_height).enumerate() {
        buf.set_line(body.x, body.y + offset as u16, line, column_width);
    }
    if columns {
        for (offset, line) in right.iter().take(visible_height).enumerate() {
            buf.set_line(
                body.x + column_width + 2,
                body.y + offset as u16,
                line,
                column_width,
            );
        }
    }
    let footer_binding = ratatui_glamour::widgets::key::Binding::new([
        ratatui_glamour::widgets::key::with_keys(&["esc", "?"]),
        ratatui_glamour::widgets::key::with_help("Esc/?", "close"),
    ]);
    let footer = dialog_help_line(theme, &[footer_binding]);
    buf.set_line(body.x, body.bottom() - 1, &footer, body.width);
}

fn split_help_columns(groups: Vec<Vec<Line<'static>>>) -> (Vec<Line<'static>>, Vec<Line<'static>>) {
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut left_height = 0usize;
    let mut right_height = 0usize;
    for group in groups {
        let height = group.len();
        if left_height <= right_height {
            if !left.is_empty() {
                left.push(blank_line());
                left_height += 1;
            }
            left.extend(group);
            left_height += height;
        } else {
            if !right.is_empty() {
                right.push(blank_line());
                right_height += 1;
            }
            right.extend(group);
            right_height += height;
        }
    }
    (left, right)
}

fn blank_line() -> Line<'static> {
    Line::from("")
}

fn help_group_lines(
    title: &str,
    bindings: &[ratatui_glamour::widgets::key::Binding],
    theme: DashboardTheme,
) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(Span::styled(
        title.to_owned(),
        Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
    ))];
    let key_width = bindings
        .iter()
        .map(|binding| UnicodeWidthStr::width(binding.help().key.as_str()))
        .max()
        .unwrap_or(0);
    for binding in bindings {
        let help = binding.help();
        let key = help.key.as_str();
        let padding = key_width.saturating_sub(UnicodeWidthStr::width(key));
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format!("{key}{}", " ".repeat(padding)),
                Style::new().fg(theme.average),
            ),
            Span::raw(" "),
            Span::styled(help.desc.clone(), Style::new().fg(theme.muted)),
        ]));
    }
    lines
}

fn dialog_help_line(
    theme: DashboardTheme,
    bindings: &[ratatui_glamour::widgets::key::Binding],
) -> Line<'static> {
    let mut model = ratatui_glamour::widgets::help::Model::new();
    model.styles = ratatui_glamour::widgets::help::Styles {
        ellipsis: Style::new().fg(theme.divider),
        short_key: Style::new().fg(theme.average),
        short_desc: Style::new().fg(theme.muted),
        short_separator: Style::new().fg(theme.divider),
        full_key: Style::new().fg(theme.primary),
        full_desc: Style::new().fg(theme.fg),
        full_separator: Style::new().fg(theme.divider),
    };
    model.short_help_view(bindings)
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

fn style_control(
    control: &mut FieldControl,
    theme: DashboardTheme,
    focused: bool,
    field_bg: Color,
) {
    let text_state = |focused: bool| textinput::StyleState {
        text: Style::new().fg(theme.fg).bg(field_bg),
        placeholder: Style::new().fg(theme.muted).bg(field_bg),
        suggestion: Style::new().fg(theme.muted).bg(field_bg),
        prompt: Style::new()
            .fg(if focused { theme.primary } else { theme.muted })
            .bg(field_bg),
    };
    let area_state = |focused: bool| textarea::StyleState {
        base: Style::new().fg(theme.fg).bg(field_bg),
        text: Style::new().fg(theme.fg).bg(field_bg),
        line_number: Style::new().fg(theme.muted).bg(field_bg),
        cursor_line_number: Style::new().fg(theme.primary).bg(field_bg),
        cursor_line: Style::new().fg(theme.fg).bg(field_bg),
        end_of_buffer: Style::new().fg(theme.muted).bg(field_bg),
        placeholder: Style::new().fg(theme.muted).bg(field_bg),
        prompt: Style::new()
            .fg(if focused { theme.primary } else { theme.muted })
            .bg(field_bg),
    };
    match control {
        FieldControl::Slider { slider } => {
            slider.filled_style = Style::new().fg(theme.primary).bg(field_bg);
            slider.track_style = Style::new().fg(theme.muted).bg(field_bg);
            slider.thumb_style = Style::new().fg(theme.fg).bg(field_bg);
            slider.value_style = text_state(focused).text;
        }
        FieldControl::Text { input } | FieldControl::Numeric { input } => {
            input.set_styles(textinput::Styles {
                focused: text_state(focused),
                blurred: text_state(false),
                cursor: textinput::CursorStyle {
                    // TextInputModel reverses this style when drawing the cursor.
                    // Swapping these makes the visible cursor block use primary as background.
                    style: Style::new().fg(theme.primary).bg(field_bg),
                },
            });
        }
        FieldControl::Secret { .. } => {}
        FieldControl::Multiline { input } | FieldControl::Json { input } => {
            input.set_styles(textarea::Styles {
                focused: area_state(focused),
                blurred: area_state(false),
                cursor: textarea::CursorStyle {
                    style: Style::new().fg(theme.primary).bg(field_bg),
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
        FieldControl::ChoiceList { .. } | FieldControl::Dropdown { .. } => {}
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
