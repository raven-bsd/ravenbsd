// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::any::Any;

use crossterm::event::KeyEvent;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui_glamour::widgets::list::{
    FilterState, Item, ItemDelegate, Model as ListModel, RenderContext,
};
use unicode_width::UnicodeWidthStr;

use crate::theme::DashboardTheme;

struct ChoiceItem {
    value: String,
}

impl Item for ChoiceItem {
    fn filter_value(&self) -> String {
        self.value.clone()
    }
}

struct ChoiceDelegate {
    theme: DashboardTheme,
}

impl ItemDelegate for ChoiceDelegate {
    fn render(&self, item: &dyn Item, context: RenderContext<'_>) -> Vec<Line<'static>> {
        let Some(item) = (item as &dyn Any).downcast_ref::<ChoiceItem>() else {
            return Vec::new();
        };
        let style = if context.selected {
            Style::new()
                .fg(self.theme.fg)
                .bg(self.theme.selected)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(self.theme.fg)
        };
        let marker = if context.selected { "> " } else { "  " };
        let text = format!("{marker}{}", item.value);
        let used = UnicodeWidthStr::width(text.as_str());
        let padded = if used >= context.width {
            text
        } else {
            format!("{text}{}", " ".repeat(context.width - used))
        };
        vec![Line::from(Span::styled(padded, style))]
    }

    fn height(&self) -> usize {
        1
    }
}

pub struct ChoicePickerState {
    pub(crate) field_id: String,
    pub(crate) title: String,
    list: ListModel<ChoiceItem, ChoiceDelegate>,
}

impl ChoicePickerState {
    pub(crate) fn new(
        field_id: impl Into<String>,
        title: impl Into<String>,
        options: Vec<String>,
        selected: &str,
        theme: DashboardTheme,
    ) -> Self {
        let items: Vec<ChoiceItem> = options
            .into_iter()
            .map(|value| ChoiceItem { value })
            .collect();
        let mut list = ListModel::new(items, ChoiceDelegate { theme }, 58, 12);
        list.show_title = false;
        list.show_filter = true;
        list.show_status_bar = true;
        list.show_pagination = true;
        list.show_help = true;
        list.filtering_enabled = true;
        list.set_filter_state(FilterState::Unfiltered);
        if let Some(index) = list.items().iter().position(|item| item.value == selected) {
            list.select(index);
        }
        Self {
            field_id: field_id.into(),
            title: title.into(),
            list,
        }
    }

    pub(crate) fn set_theme(&mut self, theme: DashboardTheme) {
        self.list.set_delegate(ChoiceDelegate { theme });
    }

    pub(crate) fn handle_key(&mut self, key: &KeyEvent) {
        self.list.handle_key(key);
    }

    pub(crate) fn setting_filter(&self) -> bool {
        self.list.setting_filter()
    }

    pub(crate) fn selected_value(&self) -> Option<String> {
        self.list.selected_item().map(|item| item.value.clone())
    }

    pub(crate) fn render(&mut self, area: Rect, buf: &mut Buffer) {
        self.list
            .set_size(area.width as usize, area.height as usize);
        for (offset, line) in self.list.view().into_iter().enumerate() {
            let y = area.y.saturating_add(offset as u16);
            if y >= area.bottom() {
                break;
            }
            buf.set_line(area.x, y, &line, area.width);
        }
    }
}

impl std::fmt::Debug for ChoicePickerState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChoicePickerState")
            .field("field_id", &self.field_id)
            .field("filter", &self.list.filter_value())
            .finish()
    }
}
