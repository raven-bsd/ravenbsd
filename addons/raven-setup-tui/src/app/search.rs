// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::any::Any;

use crossterm::event::KeyEvent;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui_glamour::widgets::list::{
    FilterState, Item, ItemDelegate, Model as ListModel, RenderContext,
};
use unicode_width::UnicodeWidthStr;

use crate::nav::SearchHit;
use crate::theme::DashboardTheme;

/// One search result item rendered by the glamour list widget.
pub(crate) struct SearchItem {
    pub(crate) hit: SearchHit,
}

impl Item for SearchItem {
    fn filter_value(&self) -> String {
        self.hit.filter_value()
    }
}

struct SearchDelegate {
    theme: DashboardTheme,
}

impl ItemDelegate for SearchDelegate {
    fn render(&self, item: &dyn Item, context: RenderContext<'_>) -> Vec<Line<'static>> {
        let Some(item) = (item as &dyn Any).downcast_ref::<SearchItem>() else {
            return Vec::new();
        };
        let title_style = if context.selected {
            Style::new()
                .fg(self.theme.fg)
                .bg(self.theme.selected)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(self.theme.fg)
        };
        let desc_style = if context.selected {
            Style::new().fg(self.theme.muted).bg(self.theme.selected)
        } else {
            Style::new().fg(self.theme.muted)
        };
        let marker = if context.selected { "> " } else { "  " };
        vec![
            Line::from(Span::styled(
                pad_line(&format!("{marker}{}", item.hit.title()), context.width),
                title_style,
            )),
            Line::from(Span::styled(
                pad_line(&format!("    {}", item.hit.description()), context.width),
                desc_style,
            )),
        ]
    }

    fn height(&self) -> usize {
        2
    }
}

fn pad_line(text: &str, width: usize) -> String {
    let used = UnicodeWidthStr::width(text);
    if used >= width {
        text.to_owned()
    } else {
        format!("{text}{}", " ".repeat(width - used))
    }
}

/// Search overlay state backed by the glamour list widget's filtering.
pub struct SearchState {
    list: ListModel<SearchItem, SearchDelegate>,
}

impl SearchState {
    /// Build a search overlay for the live navigation hits.
    pub(crate) fn new(hits: Vec<SearchHit>, theme: DashboardTheme) -> Self {
        let items: Vec<SearchItem> = hits.into_iter().map(|hit| SearchItem { hit }).collect();
        let mut list = ListModel::new(items, SearchDelegate { theme }, 70, 10);
        list.show_title = false;
        list.show_filter = true;
        list.show_status_bar = false;
        list.show_pagination = false;
        list.show_help = false;
        list.filtering_enabled = true;
        list.set_filter_state(FilterState::Filtering);
        Self { list }
    }

    pub(crate) fn set_theme(&mut self, theme: DashboardTheme) {
        self.list.set_delegate(SearchDelegate { theme });
    }

    pub(crate) fn selected_hit(&self) -> Option<SearchHit> {
        self.list.selected_item().map(|item| item.hit.clone())
    }

    pub(crate) fn handle_key(&mut self, key: &KeyEvent) {
        self.list.handle_key(key);
    }

    pub(crate) fn setting_filter(&self) -> bool {
        self.list.setting_filter()
    }

    pub(crate) fn lines(&self) -> Vec<Line<'static>> {
        self.list.view()
    }
}

impl std::fmt::Debug for SearchState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SearchState")
            .field("filter", &self.list.filter_value())
            .finish()
    }
}
