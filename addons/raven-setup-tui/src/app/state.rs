// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui_glamour::widgets::calendar::{
    self, Date as CalendarDate, Model as CalendarModel, Outcome as CalendarOutcome,
    Time as CalendarTime,
};
use raven_setup::auth::Caller;
use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ModuleKind};
use raven_setup::control::ControlPlane;
use raven_setup::operation::OperationStatus;
use raven_setup::session::{
    InvokeResult, PlanResult, ValidationResult, View, ViewNode, ViewNodeKind, ViewResult,
};
use raven_setup::transaction::{TransactionState, TransactionSummary};
use raven_setup::wire::{ErrorCode, ProtocolError};
use raven_theme::ThemeFile;
use raven_theme::config::ThemeSection;
use serde_json::{Value, json};

use super::choice::ChoicePickerState;
use super::search::SearchState;
use crate::nav::{NavRow, NavRowKind, Navigation, SearchHit};
use crate::theme::DashboardTheme;
use crate::view::{
    ABILITIES_EXTENSION, APPLY_ACTION_EXTENSION, Abilities, ClientCapabilities, DELETE_EXTENSION,
    DIALOG_CANCEL_EXTENSION, EPHEMERAL_EXTENSION, FieldBinding, FieldControl, FormField,
    IMMEDIATE_ACTION_EXTENSION, OPTIONS_EXTENSION, OptionsBinding, PickerBinding, ResultFormat,
    SELECTION_EXTENSION, SchemaForm, SelectionBinding, TABLE_FILL_EXTENSION, TABS_EXTENSION,
    row_key, table_data,
};

const DEFAULT_NAV_PAGE: usize = 10;

/// Focusable UI element on a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusItem {
    Field(String),
    Action(String),
    Selection(String),
    Discard,
}

/// Current main screen.
pub enum Screen {
    Browser,
    Page(Box<PageState>),
}

/// One locally staged checkbox-table toggle, sent only when the page is applied.
#[derive(Clone, Debug)]
pub(crate) struct PendingToggle {
    pub(crate) node_id: String,
    pub(crate) row_key: String,
    pub(crate) key_column: usize,
    pub(crate) column_index: usize,
    pub(crate) checked: bool,
    pub(crate) tone: Option<String>,
    pub(crate) capability: String,
    pub(crate) arguments: Value,
}

/// Declarative page with its session, negotiated view and form state.
pub struct PageState {
    last_caption_poll: Option<std::time::Instant>,
    pub(crate) class: String,
    pub(crate) class_title: String,
    pub(crate) page: String,
    pub(crate) title: String,
    pub(crate) session: String,
    pub(crate) revision: String,
    pub(crate) draft_revision: String,
    pub(crate) view_result: ViewResult,
    pub(crate) view: View,
    pub(crate) baseline_view: View,
    pub(crate) validation: ValidationResult,
    pub(crate) fields: BTreeMap<String, FormField>,
    pub(crate) focusables: Vec<FocusItem>,
    pub(crate) focus: usize,
    pub(crate) scroll: usize,
    pub(crate) dialog_scroll: usize,
    pub(crate) dialog_open: bool,
    pub(crate) capabilities: Vec<CapabilityDescriptor>,
    pub(crate) schemas: BTreeMap<String, Value>,
    pub(crate) baseline_state: Value,
    pub(crate) baseline_fields: BTreeMap<String, String>,
    pub(crate) synced_fields: BTreeMap<String, String>,
    pub(crate) pending_toggles: Vec<PendingToggle>,
    pub(crate) grid_columns: BTreeMap<String, usize>,
}

impl PageState {
    pub(crate) fn is_dirty(&self) -> bool {
        if !self.pending_toggles.is_empty() || self.view_result.state != self.baseline_state {
            return true;
        }
        self.fields.iter().any(|(id, field)| {
            self.baseline_fields
                .get(id)
                .is_some_and(|baseline| field.control.text() != *baseline)
        })
    }

    pub(crate) fn field_changed(&self, id: &str) -> bool {
        let Some(field) = self.fields.get(id) else {
            return false;
        };
        self.baseline_fields
            .get(id)
            .is_some_and(|baseline| field.control.text() != *baseline)
    }

    pub(crate) fn reset_baseline(&mut self) {
        self.baseline_state = self.view_result.state.clone();
        self.baseline_fields = field_values(&self.fields);
        self.synced_fields = self.baseline_fields.clone();
        self.baseline_view = self.view.clone();
        self.pending_toggles.clear();
    }

    pub(crate) fn sync_fields(&mut self) {
        self.synced_fields = field_values(&self.fields);
    }
}

fn field_values(fields: &BTreeMap<String, FormField>) -> BTreeMap<String, String> {
    fields
        .iter()
        .map(|(id, field)| (id.clone(), field.control.text()))
        .collect()
}

/// A pending plan preview.
#[derive(Clone, Debug)]
pub struct PlanOverlay {
    pub plan: PlanResult,
}

/// Transaction list overlay.
#[derive(Clone, Debug)]
pub struct TransactionListState {
    pub transactions: Vec<TransactionSummary>,
    pub selected: usize,
}

/// Operation list overlay.
#[derive(Clone, Debug)]
pub struct OperationListState {
    pub operations: Vec<OperationStatus>,
    pub selected: usize,
}

/// Capability picker overlay.
#[derive(Clone, Debug)]
pub struct CapabilityPickerState {
    pub capabilities: Vec<CapabilityDescriptor>,
    pub selected: usize,
}

/// Schema form overlay.
pub struct SchemaOverlayState {
    pub form: SchemaForm,
    pub focus: usize,
}

/// Local date/time picker overlay.
pub struct CalendarOverlayState {
    pub origin_field: String,
    pub date_field: String,
    pub time_field: String,
    pub model: CalendarModel,
}

/// Selected button in the quit confirmation dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitChoice {
    Yes,
    No,
    Apply,
}

/// One entry in the global apply-all drilldown popup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyAllEntry {
    Field {
        label: String,
        before: String,
        after: String,
    },
    Diff {
        label: String,
        before: String,
        after: String,
    },
    Warning(String),
}

/// One page's pending changes in the apply-all popup.
#[derive(Clone, Debug)]
pub struct ApplyAllPage {
    pub(crate) key: (String, String),
    pub(crate) title: String,
    pub(crate) session: String,
    pub(crate) entries: Vec<ApplyAllEntry>,
}

/// One selectable row in the apply-all drilldown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyAllRow {
    Page { page: usize },
    Entry { page: usize, entry: usize },
}

/// Focused target in the apply-all popup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyAllFocus {
    Tree,
    Apply,
    Cancel,
}

/// Global apply-all popup state.
#[derive(Clone, Debug)]
pub struct ApplyAllState {
    pub(crate) pages: Vec<ApplyAllPage>,
    pub(crate) expanded: Vec<bool>,
    pub(crate) selected: usize,
    pub(crate) focus: ApplyAllFocus,
    pub(crate) quit_after_apply: bool,
}

impl ApplyAllState {
    pub(crate) fn visible_rows(&self) -> Vec<ApplyAllRow> {
        let mut rows = Vec::new();
        for (page, info) in self.pages.iter().enumerate() {
            rows.push(ApplyAllRow::Page { page });
            if self.expanded.get(page).copied().unwrap_or(true) {
                for entry in 0..info.entries.len() {
                    rows.push(ApplyAllRow::Entry { page, entry });
                }
            }
        }
        rows
    }

    pub(crate) fn clamp_selection(&mut self) {
        let len = self.visible_rows().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub(crate) fn selected_row(&self) -> Option<ApplyAllRow> {
        self.visible_rows().get(self.selected).copied()
    }

    pub(crate) fn move_selection(&mut self, delta: isize) {
        let len = self.visible_rows().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        self.selected = (self.selected as isize + delta).clamp(0, len as isize - 1) as usize;
    }

    pub(crate) fn collapse_selected(&mut self) {
        match self.selected_row() {
            Some(ApplyAllRow::Page { page }) => {
                if let Some(expanded) = self.expanded.get_mut(page) {
                    *expanded = false;
                }
            }
            Some(ApplyAllRow::Entry { page, .. }) => {
                let page_row = self
                    .visible_rows()
                    .iter()
                    .position(|row| matches!(row, ApplyAllRow::Page { page: p } if *p == page))
                    .unwrap_or(0);
                if let Some(expanded) = self.expanded.get_mut(page) {
                    *expanded = false;
                }
                self.selected = page_row;
            }
            None => {}
        }
        self.clamp_selection();
    }

    pub(crate) fn expand_selected(&mut self) {
        if let Some(ApplyAllRow::Page { page }) = self.selected_row()
            && let Some(expanded) = self.expanded.get_mut(page)
        {
            *expanded = true;
        }
    }

    pub(crate) fn toggle_selected(&mut self) {
        if let Some(ApplyAllRow::Page { page }) = self.selected_row() {
            if let Some(expanded) = self.expanded.get_mut(page) {
                *expanded = !*expanded;
            }
            self.clamp_selection();
        }
    }

    pub(crate) fn cycle_focus(&mut self, backwards: bool) {
        self.focus = match (self.focus, backwards) {
            (ApplyAllFocus::Tree, false) => ApplyAllFocus::Apply,
            (ApplyAllFocus::Tree, true) => ApplyAllFocus::Cancel,
            (ApplyAllFocus::Apply, false) => ApplyAllFocus::Cancel,
            (ApplyAllFocus::Apply, true) => ApplyAllFocus::Tree,
            (ApplyAllFocus::Cancel, false) => ApplyAllFocus::Tree,
            (ApplyAllFocus::Cancel, true) => ApplyAllFocus::Apply,
        };
    }

    pub(crate) fn switch_button(&mut self) {
        self.focus = match self.focus {
            ApplyAllFocus::Apply => ApplyAllFocus::Cancel,
            ApplyAllFocus::Cancel => ApplyAllFocus::Apply,
            ApplyAllFocus::Tree => ApplyAllFocus::Tree,
        };
    }
}

/// Active overlay on top of the main screen.
pub enum Overlay {
    Search(Box<SearchState>),
    Help,
    Plan(PlanOverlay),
    TransactionDetail(TransactionSummary),
    Transactions(TransactionListState),
    OperationDetail(OperationStatus),
    Operations(OperationListState),
    Capabilities(CapabilityPickerState),
    Schema(SchemaOverlayState),
    Calendar(CalendarOverlayState),
    Choice(Box<ChoicePickerState>),
    ApplyAll(ApplyAllState),
    Quit {
        selected: QuitChoice,
        dirty_pages: usize,
    },
    Result {
        title: String,
        body: String,
        format: ResultFormat,
        scroll: usize,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThemeFileStamp {
    entries: Vec<(PathBuf, Option<SystemTime>, Option<u64>)>,
}

fn file_stamp(path: &Path) -> Option<(Option<SystemTime>, Option<u64>)> {
    std::fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.modified().ok(), Some(metadata.len())))
}

/// Top-level TUI state.
pub struct App {
    pub(crate) plane: ControlPlane,
    pub(crate) caller: Caller,
    pub(crate) capabilities: ClientCapabilities,
    pub(crate) theme: DashboardTheme,
    pub(crate) saved_theme: DashboardTheme,
    pub(crate) theme_path: Option<PathBuf>,
    pub(crate) theme_colour_enabled: bool,
    pub(crate) theme_file_stamp: Option<ThemeFileStamp>,
    pub(crate) ascii: bool,
    pub(crate) navigation: Navigation,
    pub(crate) nav_cursor: usize,
    pub(crate) nav_scroll: usize,
    pub(crate) nav_viewport_height: usize,
    pub(crate) screen: Screen,
    pub(crate) overlay: Option<Overlay>,
    pub(crate) dirty_pages: BTreeMap<(String, String), Box<PageState>>,
    pub(crate) last_catalog_error: Option<String>,
    pub(crate) last_event_count: usize,
    pub(crate) catalog_snapshot: Value,
}

impl App {
    /// Create the app and load live navigation.
    pub fn new(
        mut plane: ControlPlane,
        caller: Caller,
        capabilities: ClientCapabilities,
        theme: DashboardTheme,
    ) -> Self {
        let (navigation, errors) = load_navigation(&mut plane, &caller);
        let last_event_count = plane.events().len();
        let catalog_snapshot = serde_json::to_value(plane.catalog()).unwrap_or(Value::Null);
        let mut app = Self {
            plane,
            caller,
            capabilities,
            theme,
            saved_theme: theme,
            theme_path: None,
            theme_colour_enabled: theme != DashboardTheme::plain(),
            theme_file_stamp: None,
            ascii: false,
            navigation,
            nav_cursor: 0,
            nav_scroll: 0,
            nav_viewport_height: DEFAULT_NAV_PAGE,
            screen: Screen::Browser,
            overlay: None,
            dirty_pages: BTreeMap::new(),
            last_catalog_error: None,
            last_event_count,
            catalog_snapshot,
        };
        app.clamp_nav_selection();
        if let Some(error) = errors.first() {
            app.show_error(error);
        }
        app
    }

    /// Enable ASCII glyph fallbacks.
    pub fn with_ascii(mut self, ascii: bool) -> Self {
        self.ascii = ascii;
        self
    }

    /// Enable live theme-file reloading and appearance previews.
    pub fn with_theme_reload(mut self, path: impl Into<PathBuf>, colour_enabled: bool) -> Self {
        self.theme_path = Some(path.into());
        self.theme_colour_enabled = colour_enabled;
        self.theme_file_stamp = self.current_theme_stamp();
        self
    }

    fn current_theme_stamp(&self) -> Option<ThemeFileStamp> {
        let system = self.theme_path.as_ref()?;
        let mut paths = vec![system.clone()];
        let user = ThemeFile::user_path();
        if user != *system {
            paths.push(user);
        }
        Some(ThemeFileStamp {
            entries: paths
                .into_iter()
                .map(|path| {
                    let stamp = file_stamp(&path);
                    (
                        path,
                        stamp.as_ref().and_then(|value| value.0),
                        stamp.as_ref().and_then(|value| value.1),
                    )
                })
                .collect(),
        })
    }

    fn reload_saved_theme_from_disk(&mut self) {
        if let Some(path) = self.theme_path.clone() {
            self.saved_theme = DashboardTheme::load_with_system(self.theme_colour_enabled, &path);
            self.theme_file_stamp = self.current_theme_stamp();
        }
    }

    /// Poll the configured theme file for external changes.
    pub fn poll_theme_file(&mut self) -> bool {
        let Some(path) = self.theme_path.clone() else {
            return false;
        };
        let stamp = self.current_theme_stamp();
        if self.theme_file_stamp.as_ref() == stamp.as_ref() {
            return false;
        }
        self.theme_file_stamp = stamp;
        self.saved_theme = DashboardTheme::load_with_system(self.theme_colour_enabled, &path);
        if let Screen::Page(page) = &self.screen
            && page.class == "appearance"
            && page.page == "themes"
            && !page.is_dirty()
        {
            let _ = self.reload_page(true);
        }
        self.sync_theme_preview();
        true
    }

    fn preview_theme(&self) -> Option<DashboardTheme> {
        self.theme_path.as_ref()?;
        if !self.theme_colour_enabled {
            return Some(DashboardTheme::plain());
        }
        let Screen::Page(page) = &self.screen else {
            return None;
        };
        if page.class != "appearance" || page.page != "themes" {
            return None;
        }
        let name_changed = page.field_changed("theme_name");
        let choice_changed = page.field_changed("theme_choice");
        if !name_changed && !choice_changed {
            return None;
        }
        let name = if name_changed {
            page.fields.get("theme_name")?.control.text()
        } else {
            page.fields.get("theme_choice")?.control.choice_value()
        };
        let state = page.view_result.state.as_object()?;
        let variant = state
            .get("variant")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let background = state
            .get("background")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut colors = BTreeMap::new();
        if let Some(colors_value) = state.get("colors").and_then(Value::as_object) {
            for (key, value) in colors_value {
                if let Some(text) = value.as_str() {
                    colors.insert(key.clone(), text.to_owned());
                }
            }
        }
        let file = ThemeFile {
            theme: ThemeSection {
                name: Some(name),
                variant,
                background,
            },
            colors,
        };
        let palette = file.palette().ok()?;
        Some(DashboardTheme::from_palette(&palette))
    }

    /// Synchronize the active UI theme with live appearance previews or the saved theme.
    pub(crate) fn sync_theme_preview(&mut self) {
        let target = self.preview_theme().unwrap_or(self.saved_theme);
        if target != self.theme {
            self.theme = target;
            self.refresh_overlay_theme();
        }
    }

    fn refresh_overlay_theme(&mut self) {
        match &mut self.overlay {
            Some(Overlay::Search(state)) => state.set_theme(self.theme),
            Some(Overlay::Choice(state)) => state.set_theme(self.theme),
            Some(Overlay::Calendar(state)) => {
                state.model.styles = calendar_styles(self.theme);
            }
            _ => {}
        }
    }

    fn refresh_after_apply(&mut self) {
        self.reload_saved_theme_from_disk();
        self.sync_theme_preview();
    }

    pub fn navigation(&self) -> &Navigation {
        &self.navigation
    }

    pub fn screen(&self) -> &Screen {
        &self.screen
    }

    pub fn overlay(&self) -> Option<&Overlay> {
        self.overlay.as_ref()
    }

    pub fn theme(&self) -> &DashboardTheme {
        &self.theme
    }

    pub fn capabilities(&self) -> &ClientCapabilities {
        &self.capabilities
    }

    pub fn ascii(&self) -> bool {
        self.ascii
    }

    pub fn plane(&self) -> &ControlPlane {
        &self.plane
    }

    pub fn plane_mut(&mut self) -> &mut ControlPlane {
        &mut self.plane
    }

    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    pub(crate) fn active_page_dirty(&self) -> bool {
        matches!(&self.screen, Screen::Page(page) if page.is_dirty())
    }

    pub(crate) fn dirty_page_keys(&self) -> BTreeSet<(String, String)> {
        let mut keys: BTreeSet<(String, String)> = self
            .dirty_pages
            .iter()
            .filter(|(_, page)| page.is_dirty())
            .map(|(key, _)| key.clone())
            .collect();
        if let Screen::Page(page) = &self.screen
            && page.is_dirty()
        {
            keys.insert((page.class.clone(), page.page.clone()));
        }
        keys
    }

    fn park_or_close_page(&mut self, page: Box<PageState>) {
        if page.is_dirty() {
            self.dirty_pages
                .insert((page.class.clone(), page.page.clone()), page);
        } else {
            let caller = self.caller.clone();
            let _ = self.plane.close_session(&caller, &page.session);
        }
    }

    fn reset_active_baseline(&mut self) {
        let key = match &mut self.screen {
            Screen::Page(page) => {
                page.reset_baseline();
                Some((page.class.clone(), page.page.clone()))
            }
            Screen::Browser => None,
        };
        if let Some(key) = key {
            self.dirty_pages.remove(&key);
        }
    }

    fn show_error(&mut self, error: &ProtocolError) -> bool {
        let code = error.code.as_str().to_owned();
        let message = error.message.clone();
        if matches!(
            &self.overlay,
            Some(Overlay::Error {
                code: existing_code,
                message: existing_message,
            }) if *existing_code == code && *existing_message == message
        ) {
            return false;
        }
        self.overlay = Some(Overlay::Error { code, message });
        true
    }

    fn pending_change_count(&self) -> usize {
        let active = usize::from(self.active_page_dirty());
        active
            + self
                .dirty_pages
                .values()
                .filter(|page| page.is_dirty())
                .count()
    }

    fn open_quit_dialog(&mut self) {
        self.overlay = Some(Overlay::Quit {
            selected: QuitChoice::No,
            dirty_pages: self.pending_change_count(),
        });
    }

    fn apply_all_snapshot(&self, page: &PageState) -> PendingApplyPage {
        let mut entries = Vec::new();
        let mut seen = BTreeSet::new();
        for item in &page.focusables {
            if let FocusItem::Field(id) = item
                && seen.insert(id.clone())
                && let Some(entry) = field_change_entry(page, id)
            {
                entries.push(entry);
            }
        }
        for id in page.fields.keys() {
            if seen.insert(id.clone())
                && let Some(entry) = field_change_entry(page, id)
            {
                entries.push(entry);
            }
        }
        PendingApplyPage {
            key: (page.class.clone(), page.page.clone()),
            title: page_location_title(&self.navigation, &page.class, &page.page, &page.title),
            session: page.session.clone(),
            entries,
            state_changed: page.view_result.state != page.baseline_state,
        }
    }

    fn open_apply_all(&mut self, quit_after_apply: bool) {
        let caller = self.caller.clone();
        let flush_error = match &mut self.screen {
            Screen::Page(page) if page.is_dirty() => {
                flush_page_edits(&mut self.plane, &caller, &self.capabilities, page, true).err()
            }
            _ => None,
        };
        if let Some(error) = flush_error {
            self.show_error(&error);
            return;
        }
        let keys: Vec<(String, String)> = self.dirty_pages.keys().cloned().collect();
        for key in keys {
            let Some(mut page) = self.dirty_pages.remove(&key) else {
                continue;
            };
            if !page.is_dirty() {
                let _ = self.plane.close_session(&caller, &page.session);
                continue;
            }
            let result = flush_page_edits(
                &mut self.plane,
                &caller,
                &self.capabilities,
                &mut page,
                true,
            );
            if let Err(error) = result {
                self.dirty_pages.insert(key, page);
                self.show_error(&error);
                return;
            }
            self.dirty_pages.insert(key, page);
        }

        let mut pending = Vec::new();
        if let Screen::Page(page) = &self.screen
            && page.is_dirty()
        {
            pending.push(self.apply_all_snapshot(page));
        }
        for page in self.dirty_pages.values() {
            if page.is_dirty() {
                pending.push(self.apply_all_snapshot(page));
            }
        }
        pending.sort_by(|left, right| {
            left.title
                .cmp(&right.title)
                .then_with(|| left.key.cmp(&right.key))
        });
        if pending.is_empty() {
            return;
        }

        let mut pages = Vec::new();
        for snapshot in pending {
            let plan = match self.plane.plan(&caller, &snapshot.session) {
                Ok(plan) => plan,
                Err(error) => {
                    self.show_error(&error);
                    return;
                }
            };
            let mut entries = snapshot.entries;
            if entries.is_empty() && snapshot.state_changed {
                for diff in &plan.diff {
                    entries.push(diff_entry(diff));
                }
                if entries.is_empty() {
                    entries.push(ApplyAllEntry::Diff {
                        label: "draft state".to_owned(),
                        before: "previous".to_owned(),
                        after: "changed".to_owned(),
                    });
                }
            }
            for warning in plan.warnings {
                entries.push(ApplyAllEntry::Warning(warning));
            }
            if entries.is_empty() {
                continue;
            }
            pages.push(ApplyAllPage {
                key: snapshot.key,
                title: snapshot.title,
                session: snapshot.session,
                entries,
            });
        }
        if pages.is_empty() {
            return;
        }
        let count = pages.len();
        self.overlay = Some(Overlay::ApplyAll(ApplyAllState {
            pages,
            expanded: vec![true; count],
            selected: 0,
            focus: ApplyAllFocus::Tree,
            quit_after_apply,
        }));
    }

    fn confirm_apply_all(&mut self, pages: &[ApplyAllPage], quit_after_apply: bool) -> bool {
        let caller = self.caller.clone();
        let session_ids: Vec<String> = pages.iter().map(|page| page.session.clone()).collect();
        let keys: Vec<(String, String)> = pages.iter().map(|page| page.key.clone()).collect();
        match self.plane.apply_coordinated(&caller, &session_ids) {
            Ok(applied) => {
                let state = applied.state;
                let transaction_id = applied.transaction_id;
                let summary = self.plane.transaction_get(&caller, &transaction_id).ok();
                for key in &keys {
                    if let Some(page) = self.dirty_pages.remove(key) {
                        let _ = self.plane.close_session(&caller, &page.session);
                    }
                }
                let active_applied = match &self.screen {
                    Screen::Page(page) => keys
                        .iter()
                        .any(|(class, page_id)| class == &page.class && page_id == &page.page),
                    Screen::Browser => false,
                };
                if active_applied {
                    if let Err(error) = self.reload_page(true) {
                        self.show_error(&error);
                        return true;
                    }
                    self.reset_active_baseline();
                }
                self.refresh_after_apply();
                if quit_after_apply && state == TransactionState::Committed {
                    return false;
                }
                self.overlay = summary.map(Overlay::TransactionDetail);
                true
            }
            Err(error) => {
                self.show_error(&error);
                true
            }
        }
    }

    /// Open a class page through a revision-bound session.
    pub fn open_page(&mut self, class: &str, page: &str) -> Result<(), ProtocolError> {
        let Some((class_node, _)) = self.navigation.page(class, page) else {
            let error = ProtocolError::new(
                ErrorCode::Unavailable,
                format!("page `{class}/{page}` is not available"),
            );
            self.show_error(&error);
            return Err(error);
        };
        if class_node.disabled {
            let error =
                ProtocolError::new(ErrorCode::Unavailable, format!("`{class}` is disabled"));
            self.show_error(&error);
            return Err(error);
        }
        let key = (class.to_owned(), page.to_owned());
        if matches!(
            &self.screen,
            Screen::Page(active) if active.class == class && active.page == page
        ) {
            return Ok(());
        }
        if let Some(cached) = self.dirty_pages.remove(&key) {
            let old = std::mem::replace(&mut self.screen, Screen::Browser);
            if let Screen::Page(old) = old {
                self.park_or_close_page(old);
            }
            self.screen = Screen::Page(cached);
            return Ok(());
        }
        let caller = self.caller.clone();
        let (opened, result) = match self.plane.open_session_view(&caller, class, page) {
            Ok(opened) => opened,
            Err(error) => {
                self.show_error(&error);
                return Err(error);
            }
        };
        let view = match self.capabilities.negotiate(&result.view) {
            Ok(view) => view,
            Err(error) => {
                let _ = self.plane.close_session(&caller, &opened.session);
                self.show_error(&error);
                return Err(error);
            }
        };
        let class_node = self.navigation.class(class);
        let class_title = class_node
            .map(|node| node.title.clone())
            .unwrap_or_else(|| class.to_owned());
        let capabilities = class_node
            .map(|node| node.capabilities.clone())
            .unwrap_or_default();
        let page_title = self
            .navigation
            .page(class, page)
            .map(|(_, page)| page.title.clone())
            .unwrap_or_else(|| page.to_owned());
        let title = view
            .title
            .clone()
            .or_else(|| result.view.title.clone())
            .unwrap_or(page_title);
        let mut schemas = BTreeMap::new();
        let mut fields = BTreeMap::new();
        let mut focusables = Vec::new();
        populate_fields(
            &mut self.plane,
            &caller,
            &opened.session,
            &view,
            &mut schemas,
            &mut fields,
            &mut focusables,
        );
        let dialog_open = view_has_dialog(&view);
        let full_table = view_has_full_table(&view);
        if !dialog_open && !full_table {
            focusables.push(FocusItem::Discard);
        }
        if let Some(FocusItem::Field(id)) = focusables.first()
            && let Some(field) = fields.get_mut(id)
        {
            field.control.focus();
        }
        let baseline_state = result.state.clone();
        let baseline_fields = field_values(&fields);
        let synced_fields = baseline_fields.clone();
        let baseline_view = view.clone();
        let state = PageState {
            last_caption_poll: None,
            class: class.to_owned(),
            class_title: class_title.clone(),
            page: page.to_owned(),
            title: title.clone(),
            session: opened.session,
            revision: result.revision.clone(),
            draft_revision: result.draft_revision.clone(),
            validation: result.validation.clone(),
            view_result: result,
            view,
            baseline_view,
            fields,
            focusables,
            focus: 0,
            scroll: 0,
            dialog_scroll: 0,
            dialog_open,
            pending_toggles: Vec::new(),
            capabilities,
            schemas,
            baseline_state,
            baseline_fields,
            synced_fields,
            grid_columns: BTreeMap::new(),
        };
        let old = std::mem::replace(&mut self.screen, Screen::Browser);
        if let Screen::Page(old) = old {
            self.park_or_close_page(old);
        }
        self.screen = Screen::Page(Box::new(state));
        Ok(())
    }

    /// Open a capability schema form for the active page class.
    pub fn open_schema_form(&mut self, capability: &str) -> Result<(), ProtocolError> {
        if !matches!(self.screen, Screen::Page(_)) {
            let error = ProtocolError::new(ErrorCode::Unavailable, "no active page");
            self.show_error(&error);
            return Err(error);
        }
        let caller = self.caller.clone();
        let schema = match self.plane.schema(&caller, capability) {
            Ok(schema) => schema,
            Err(error) => {
                self.show_error(&error);
                return Err(error);
            }
        };
        let mut form = match SchemaForm::from_schema(capability, &schema.schema) {
            Ok(form) => form,
            Err(error) => {
                self.show_error(&error);
                return Err(error);
            }
        };
        if let Some(field) = form.fields.first_mut() {
            field.control.focus();
        }
        self.overlay = Some(Overlay::Schema(SchemaOverlayState { form, focus: 0 }));
        Ok(())
    }

    /// Re-scan installed modules and rebuild navigation.
    pub fn refresh_catalog(&mut self) {
        let caller = self.caller.clone();
        if let Err(error) = self.plane.refresh_modules() {
            self.last_catalog_error = Some(format!("{}: {}", error.code.as_str(), error.message));
            self.show_error(&error);
            return;
        }
        self.last_catalog_error = None;
        let (navigation, errors) = load_navigation(&mut self.plane, &caller);
        self.navigation = navigation;
        self.catalog_snapshot = serde_json::to_value(self.plane.catalog()).unwrap_or(Value::Null);
        self.last_event_count = self.plane.events().len();
        self.clamp_nav_selection();
        if let Some(error) = errors.first() {
            self.show_error(error);
        }
    }

    /// Re-scan installed modules and update navigation only when the catalog changed.
    pub fn poll_registry(&mut self) -> bool {
        let caller = self.caller.clone();
        if let Err(error) = self.plane.refresh_modules() {
            let text = format!("{}: {}", error.code.as_str(), error.message);
            if self.last_catalog_error.as_deref() != Some(text.as_str()) {
                self.last_catalog_error = Some(text);
                self.show_error(&error);
                return true;
            }
            return false;
        }
        self.last_catalog_error = None;
        let after = serde_json::to_value(self.plane.catalog()).unwrap_or(Value::Null);
        if after == self.catalog_snapshot {
            return false;
        }
        let (navigation, errors) = load_navigation(&mut self.plane, &caller);
        self.navigation = navigation;
        self.catalog_snapshot = after;
        self.last_event_count = self.plane.events().len();
        self.clamp_nav_selection();
        if let Some(error) = errors.first() {
            self.show_error(error);
        }
        if matches!(self.screen, Screen::Page(_)) {
            let _ = self.reload_page(true);
        }
        true
    }

    /// Open the transaction list overlay.
    pub fn open_transactions(&mut self) -> Result<(), ProtocolError> {
        let caller = self.caller.clone();
        match self.plane.transaction_list(&caller, None) {
            Ok(list) => {
                self.overlay = Some(Overlay::Transactions(TransactionListState {
                    transactions: list.transactions,
                    selected: 0,
                }));
                Ok(())
            }
            Err(error) => {
                self.show_error(&error);
                Err(error)
            }
        }
    }

    /// Confirm the selected transaction.
    pub fn confirm_selected_transaction(&mut self) -> Result<(), ProtocolError> {
        let Some(id) = self.selected_transaction_id() else {
            let error = ProtocolError::new(ErrorCode::Usage, "no transaction selected");
            self.show_error(&error);
            return Err(error);
        };
        self.confirm_transaction(&id);
        Ok(())
    }

    /// Roll back the selected transaction when available.
    pub fn rollback_selected_transaction(&mut self) -> Result<(), ProtocolError> {
        let Some(id) = self.selected_transaction_id() else {
            let error = ProtocolError::new(ErrorCode::Usage, "no transaction selected");
            self.show_error(&error);
            return Err(error);
        };
        self.rollback_transaction(&id);
        Ok(())
    }

    /// Open the operation list overlay.
    pub fn open_operations(&mut self) -> Result<(), ProtocolError> {
        let caller = self.caller.clone();
        match self.plane.list_operations(&caller, None) {
            Ok(list) => {
                self.overlay = Some(Overlay::Operations(OperationListState {
                    operations: list.operations,
                    selected: 0,
                }));
                Ok(())
            }
            Err(error) => {
                self.show_error(&error);
                Err(error)
            }
        }
    }

    /// Cancel the selected operation.
    pub fn cancel_selected_operation(&mut self) -> Result<(), ProtocolError> {
        let Some(id) = self.selected_operation_id() else {
            let error = ProtocolError::new(ErrorCode::Usage, "no operation selected");
            self.show_error(&error);
            return Err(error);
        };
        self.cancel_operation(&id);
        Ok(())
    }

    /// Handle one key press; returns false when the app should quit.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            if matches!(self.overlay, Some(Overlay::Quit { .. })) {
                return false;
            }
            self.open_quit_dialog();
            return true;
        }
        if self.overlay.is_some() {
            return self.handle_overlay_key(key);
        }
        match self.screen {
            Screen::Browser => self.handle_browser_key(key),
            Screen::Page(_) => self.handle_page_key(key),
        }
    }

    // Merge transient captions only: a full reload would overwrite local edits.
    fn refresh_action_captions(&mut self, force: bool) -> bool {
        use raven_setup::sdk::view::{
            BUSY_CAPTION_EXTENSION as BUSY, LIVE_OPTIONS_EXTENSION as OPTIONS,
            LIVE_READING_EXTENSION as LIVE,
        };
        let Screen::Page(page) = &mut self.screen else {
            return false;
        };
        fn meters(nodes: &[raven_setup::session::ViewNode], ids: &mut Vec<String>) {
            for n in nodes {
                if n.kind == ViewNodeKind::Progress
                    && n.extensions.get(LIVE) == Some(&Value::Bool(true))
                {
                    ids.push(n.id.clone());
                }
                meters(&n.children, ids);
            }
        }
        if !force
            && (page
                .last_caption_poll
                .is_some_and(|t| t.elapsed().as_millis() < 250))
        {
            return false;
        }
        let mut live_meters = Vec::new();
        meters(&page.view.nodes, &mut live_meters);
        if !force
            && live_meters.is_empty()
            && !(page.fields.keys().any(|id| {
                find_node(&page.view, id).is_some_and(|n| {
                    n.extensions.contains_key(LIVE)
                        || n.extensions.get(OPTIONS) == Some(&Value::Bool(true))
                })
            }) || page
                .fields
                .values()
                .filter_map(|f| f.slider_action.as_ref())
                .any(|(id, _)| {
                    find_node(&page.view, id).is_some_and(|n| n.extensions.contains_key(BUSY))
                }))
        {
            return false;
        }
        page.last_caption_poll = Some(std::time::Instant::now());
        let result = self.plane.view(&self.caller, &page.session, &page.page);
        let mut changed = false;
        if let Ok(result) = &result {
            for id in live_meters {
                if let Some(old) = find_node_mut(&mut page.view.nodes, &id)
                    && let Some(new) = find_node(&result.view, &id)
                    && new.kind == ViewNodeKind::Progress
                    && old.value != new.value
                {
                    old.value = new.value.clone();
                    changed = true;
                }
            }
            let lists: Vec<_> = page
                .fields
                .keys()
                .filter(|id| {
                    let Some(old) = find_node(&page.view, id) else {
                        return false;
                    };
                    old.extensions.get(OPTIONS) == Some(&Value::Bool(true))
                        && find_node(&result.view, id).is_some_and(|new| {
                            old.extensions.get(OPTIONS_EXTENSION)
                                != new.extensions.get(OPTIONS_EXTENSION)
                                || old.value != new.value
                        })
                })
                .cloned()
                .collect();
            if !lists.is_empty() {
                // Rebuild bindings, actions and headings from the same observation.
                // Preserve local edits which have not yet reached the draft.
                let edits: Vec<_> = page
                    .fields
                    .iter()
                    .filter_map(|(id, field)| {
                        let value = field.control.text();
                        (page.synced_fields.get(id) != Some(&value)).then(|| (id.clone(), value))
                    })
                    .collect();
                let old_synced = page.synced_fields.clone();
                if let Err(error) = install_view(
                    &mut self.plane,
                    &self.caller,
                    &self.capabilities,
                    page,
                    true,
                    result.clone(),
                ) {
                    self.show_error(&error);
                    return true;
                }
                for id in lists {
                    if page.baseline_fields.get(&id) == old_synced.get(&id)
                        && let Some(value) = page.synced_fields.get(&id)
                    {
                        page.baseline_fields.insert(id, value.clone());
                    }
                }
                for (id, value) in edits {
                    if let Some(field) = page.fields.get_mut(&id) {
                        field.control.set_text(&value);
                    }
                }
                changed = true;
            }
            for (id, field) in &mut page.fields {
                if let Some(value) =
                    find_node(&result.view, id).and_then(|n| n.extensions.get(LIVE))
                    && (value.is_boolean() || value.is_number())
                    && field.control.text() != value.to_string()
                {
                    field.control.set_text(&value.to_string());
                    changed = true;
                }
            }
        }
        for (id, _) in page
            .fields
            .values()
            .filter_map(|f| f.slider_action.as_ref())
        {
            let Some(node) = find_node_mut(&mut page.view.nodes, id) else {
                continue;
            };
            let caption = result
                .as_ref()
                .ok()
                .and_then(|r| find_node(&r.view, id))
                .and_then(|n| n.extensions.get(BUSY))
                .filter(|v| v.is_string());
            if node.extensions.get(BUSY) != caption {
                changed = true;
                node.extensions.remove(BUSY);
                if let Some(value) = caption {
                    node.extensions.insert(BUSY.into(), value.clone());
                }
            }
        }
        if let Err(error) = result {
            self.show_error(&error);
            return true;
        }
        changed
    }

    /// Periodic housekeeping (confirmed-commit deadlines, progress refresh).
    /// Returns whether a redraw is needed.
    pub fn tick(&mut self) -> bool {
        let caller = self.caller.clone();
        let mut changed = self.refresh_action_captions(false);
        let expired = match self.plane.tick() {
            Ok(expired) => expired,
            Err(error) => {
                changed |= self.show_error(&error);
                Vec::new()
            }
        };
        if !expired.is_empty() {
            changed = true;
            if let Some(Overlay::TransactionDetail(summary)) = &self.overlay
                && expired.contains(&summary.transaction_id)
            {
                let id = summary.transaction_id.clone();
                if let Ok(updated) = self.plane.transaction_get(&caller, &id) {
                    self.overlay = Some(Overlay::TransactionDetail(updated));
                }
            }
            if matches!(self.screen, Screen::Page(_)) {
                let _ = self.reload_page(true);
            }
        }
        if let Some(Overlay::OperationDetail(status)) = &self.overlay {
            let id = status.id.clone();
            if let Ok(updated) = self.plane.get_operation(&caller, &id) {
                self.overlay = Some(Overlay::OperationDetail(updated));
                changed = true;
            }
        }
        changed
    }

    fn handle_browser_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                self.open_quit_dialog();
            }
            KeyCode::Char('a') => self.open_apply_all(false),
            KeyCode::Up | KeyCode::Char('k') => self.step_nav_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.step_nav_cursor(1),
            KeyCode::PageUp => self.page_nav_cursor(-1),
            KeyCode::PageDown => self.page_nav_cursor(1),
            KeyCode::Enter => self.activate_nav_cursor(),
            KeyCode::Char('/') => self.open_search(),
            KeyCode::Char('?') => self.overlay = Some(Overlay::Help),
            KeyCode::Char('t') => {
                let _ = self.open_transactions();
            }
            KeyCode::Char('o') => {
                let _ = self.open_operations();
            }
            KeyCode::Char('r') => self.refresh_catalog(),
            _ => {}
        }
        true
    }

    fn handle_page_key(&mut self, key: KeyEvent) -> bool {
        let key = if key.code == KeyCode::Char(' ')
            && match self.current_focus() {
                Some(FocusItem::Action(_) | FocusItem::Discard) => true,
                Some(FocusItem::Field(id)) => matches!(&self.screen, Screen::Page(p)
                if p.fields.get(&id).is_some_and(|f| f.slider_action.is_some())),
                _ => false,
            } {
            KeyEvent {
                code: KeyCode::Enter,
                ..key
            }
        } else {
            key
        };
        if self.handle_focused_dropdown_key(&key) {
            return true;
        }
        if key.code == KeyCode::Esc {
            if let Some(id) = self.dialog_cancel_action() {
                self.invoke_action(&id);
            } else {
                self.cancel_page();
            }
            return true;
        }
        if self.handle_focused_list_key(&key) {
            return true;
        }
        let focused_text = self.focused_text_control();
        if focused_text {
            match key.code {
                KeyCode::Tab => {
                    self.move_focus(1);
                    return true;
                }
                KeyCode::BackTab => {
                    self.move_focus(-1);
                    return true;
                }
                KeyCode::Enter => {
                    if let Some(FocusItem::Field(id)) = self.current_focus() {
                        self.commit_field(&id);
                    }
                    return true;
                }
                KeyCode::Up if self.focused_is_multiline() => {
                    self.forward_focus_key(&key);
                    return true;
                }
                KeyCode::Down if self.focused_is_multiline() => {
                    self.forward_focus_key(&key);
                    return true;
                }
                KeyCode::Up => {
                    self.move_focus(-1);
                    return true;
                }
                KeyCode::Down => {
                    self.move_focus(1);
                    return true;
                }
                KeyCode::PageUp => {
                    self.scroll_page(-5);
                    return true;
                }
                KeyCode::PageDown => {
                    self.scroll_page(5);
                    return true;
                }
                KeyCode::Char(character)
                    if character.is_ascii()
                        && !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.forward_focus_key(&key);
                    return true;
                }
                KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Home
                | KeyCode::End => {
                    self.forward_focus_key(&key);
                    return true;
                }
                _ => {}
            }
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('p') if control => self.preview_plan(),
            KeyCode::Char('a') if control => self.open_apply_all(false),
            KeyCode::Char('f') if control => self.open_capability_picker(),
            KeyCode::Char('r') if control => {
                if let Err(error) = self.reload_page(true) {
                    self.show_error(&error);
                }
            }
            KeyCode::Char('t') if control => {
                let _ = self.open_transactions();
            }
            KeyCode::Char('o') if control => {
                let _ = self.open_operations();
            }
            KeyCode::Char('p') => self.preview_plan(),
            KeyCode::Char('a') => self.open_apply_all(false),
            KeyCode::Char('f') => self.open_capability_picker(),
            KeyCode::Char('?') => self.overlay = Some(Overlay::Help),
            KeyCode::Char('/') => self.open_search(),
            KeyCode::Char('t') => {
                let _ = self.open_transactions();
            }
            KeyCode::Char('o') => {
                let _ = self.open_operations();
            }
            KeyCode::Char('r') => {
                if let Err(error) = self.reload_page(true) {
                    self.show_error(&error);
                }
            }
            KeyCode::Char('[')
                if !control
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && self.page_has_tabs() =>
            {
                self.switch_tabs(-1);
            }
            KeyCode::Char(']')
                if !control
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && self.page_has_tabs() =>
            {
                self.switch_tabs(1);
            }
            KeyCode::Delete => {
                if let Some(FocusItem::Selection(id)) = self.current_focus() {
                    self.delete_selected_row(&id);
                }
            }
            KeyCode::Tab => self.move_focus(1),
            KeyCode::BackTab => self.move_focus(-1),
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
                if matches!((&self.screen,self.current_focus()),(Screen::Page(page),Some(FocusItem::Field(id)))
                    if matches!(page.fields.get(&id).map(|f|&f.control),Some(FieldControl::Slider{slider}) if slider.vertical)) =>
            {
                match key.code {
                    KeyCode::Left => self.move_focus(-1),
                    KeyCode::Right => self.move_focus(1),
                    _ => self.forward_focus_key(&key),
                }
            }
            KeyCode::Up => self.handle_up_down(-1),
            KeyCode::Down => self.handle_up_down(1),
            KeyCode::Enter => match self.current_focus() {
                Some(FocusItem::Field(id)) => self.commit_field(&id),
                Some(FocusItem::Action(id)) => self.invoke_action(&id),
                Some(FocusItem::Selection(id)) => self.open_selection_info(&id),
                Some(FocusItem::Discard) => self.discard_active_page(),
                None => {}
            },
            KeyCode::Home | KeyCode::End
                if matches!(&self.screen, Screen::Page(page)
                if matches!(self.current_focus(), Some(FocusItem::Field(id))
                    if page.fields.get(&id).is_some_and(|f| matches!(f.control, FieldControl::Slider { .. })))) =>
            {
                self.forward_focus_key(&key)
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => {
                if let Some(FocusItem::Selection(id)) = self.current_focus() {
                    match key.code {
                        KeyCode::Left => self.move_ability_column(&id, -1),
                        KeyCode::Right => self.move_ability_column(&id, 1),
                        KeyCode::Char(' ') => self.toggle_ability_cell(&id),
                        _ => {}
                    }
                } else {
                    self.forward_focus_key(&key);
                }
            }
            KeyCode::PageUp => self.scroll_page(-5),
            KeyCode::PageDown => self.scroll_page(5),
            _ => {}
        }
        true
    }

    fn handle_overlay_key(&mut self, key: KeyEvent) -> bool {
        let Some(mut overlay) = self.overlay.take() else {
            return true;
        };
        let mut keep = true;
        match &mut overlay {
            Overlay::Search(state) => {
                if key.code == KeyCode::Esc {
                    keep = false;
                } else if key.code == KeyCode::Enter && !state.setting_filter() {
                    let hit = state.selected_hit();
                    keep = false;
                    if let Some(hit) = hit {
                        self.activate_search_hit(hit);
                    }
                } else {
                    state.handle_key(&key);
                }
            }
            Overlay::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::Char('q')
                ) {
                    keep = false;
                }
            }
            Overlay::ApplyAll(state) => {
                let confirm = |app: &mut App, state: &ApplyAllState| -> bool {
                    let pages = state.pages.clone();
                    let quit_after = state.quit_after_apply;
                    app.confirm_apply_all(&pages, quit_after)
                };
                match state.focus {
                    ApplyAllFocus::Tree => match key.code {
                        KeyCode::Esc => keep = false,
                        KeyCode::Tab => state.focus = ApplyAllFocus::Apply,
                        KeyCode::BackTab => state.focus = ApplyAllFocus::Cancel,
                        KeyCode::Up | KeyCode::Char('k') => state.move_selection(-1),
                        KeyCode::Down | KeyCode::Char('j') => state.move_selection(1),
                        KeyCode::PageUp => state.move_selection(-10),
                        KeyCode::PageDown => state.move_selection(10),
                        KeyCode::Left | KeyCode::Char('h') => state.collapse_selected(),
                        KeyCode::Right | KeyCode::Char('l') => state.expand_selected(),
                        KeyCode::Char(' ') => state.toggle_selected(),
                        KeyCode::Enter | KeyCode::Char('a') => {
                            keep = false;
                            if !confirm(self, state) {
                                return false;
                            }
                        }
                        _ => {}
                    },
                    ApplyAllFocus::Apply | ApplyAllFocus::Cancel => match key.code {
                        KeyCode::Esc => keep = false,
                        KeyCode::Tab => state.cycle_focus(false),
                        KeyCode::BackTab => state.cycle_focus(true),
                        KeyCode::Left
                        | KeyCode::Right
                        | KeyCode::Char('h')
                        | KeyCode::Char('l') => {
                            state.switch_button();
                        }
                        KeyCode::Char('a') => {
                            keep = false;
                            if !confirm(self, state) {
                                return false;
                            }
                        }
                        KeyCode::Enter | KeyCode::Char(' ') => match state.focus {
                            ApplyAllFocus::Apply => {
                                keep = false;
                                if !confirm(self, state) {
                                    return false;
                                }
                            }
                            ApplyAllFocus::Cancel => keep = false,
                            ApplyAllFocus::Tree => {}
                        },
                        _ => {}
                    },
                }
            }
            Overlay::Quit {
                selected,
                dirty_pages,
            } => {
                let has_dirty = *dirty_pages > 0;
                let choices: &[QuitChoice] = if has_dirty {
                    &[QuitChoice::Yes, QuitChoice::No, QuitChoice::Apply]
                } else {
                    &[QuitChoice::Yes, QuitChoice::No]
                };
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => return false,
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Char('q') => {
                        keep = false;
                    }
                    KeyCode::Char('a') if has_dirty => {
                        keep = false;
                        self.open_apply_all(true);
                    }
                    KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Tab
                    | KeyCode::BackTab
                    | KeyCode::Char('h')
                    | KeyCode::Char('l') => {
                        let index = choices
                            .iter()
                            .position(|choice| choice == selected)
                            .unwrap_or(1);
                        let next = match key.code {
                            KeyCode::Left | KeyCode::Up | KeyCode::BackTab | KeyCode::Char('h') => {
                                (index + choices.len() - 1) % choices.len()
                            }
                            _ => (index + 1) % choices.len(),
                        };
                        *selected = choices[next];
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => match *selected {
                        QuitChoice::Yes => return false,
                        QuitChoice::No => keep = false,
                        QuitChoice::Apply => {
                            keep = false;
                            self.open_apply_all(true);
                        }
                    },
                    _ => {}
                }
            }
            Overlay::Result { scroll, .. } => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => keep = false,
                KeyCode::Up | KeyCode::Char('k') => {
                    *scroll = scroll.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll = scroll.saturating_add(1);
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(8);
                }
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(8);
                }
                KeyCode::Home => *scroll = 0,
                _ => {}
            },
            Overlay::Error { .. } => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                    keep = false;
                }
            }
            Overlay::Plan(plan_overlay) => match key.code {
                KeyCode::Esc => {
                    keep = false;
                }
                KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Char('a') => {
                    let plan = plan_overlay.plan.clone();
                    keep = false;
                    self.apply_plan(plan);
                }
                _ => {}
            },
            Overlay::TransactionDetail(summary) => match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Char('c') if summary.state == TransactionState::AwaitingConfirmation => {
                    let id = summary.transaction_id.clone();
                    keep = false;
                    self.confirm_transaction(&id);
                }
                KeyCode::Char('r') => {
                    let id = summary.transaction_id.clone();
                    keep = false;
                    self.rollback_transaction(&id);
                }
                _ => {}
            },
            Overlay::Transactions(list) => match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Up | KeyCode::Char('k') => {
                    list.selected = list.selected.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if list.selected + 1 < list.transactions.len() {
                        list.selected += 1;
                    }
                }
                KeyCode::Enter => {
                    if let Some(selected) = list.transactions.get(list.selected) {
                        let id = selected.transaction_id.clone();
                        let caller = self.caller.clone();
                        match self.plane.transaction_get(&caller, &id) {
                            Ok(summary) => {
                                self.overlay = Some(Overlay::TransactionDetail(summary));
                                keep = false;
                            }
                            Err(error) => {
                                self.show_error(&error);
                            }
                        }
                    }
                }
                KeyCode::Char('c') => {
                    if let Some(selected) = list.transactions.get(list.selected) {
                        let id = selected.transaction_id.clone();
                        keep = false;
                        self.confirm_transaction(&id);
                    }
                }
                KeyCode::Char('r') => {
                    if let Some(selected) = list.transactions.get(list.selected) {
                        let id = selected.transaction_id.clone();
                        keep = false;
                        self.rollback_transaction(&id);
                    }
                }
                _ => {}
            },
            Overlay::OperationDetail(status) => match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Char('x') => {
                    let id = status.id.clone();
                    self.cancel_operation_from_detail(&id);
                    keep = false;
                }
                KeyCode::Char('r') => {
                    let id = status.id.clone();
                    let caller = self.caller.clone();
                    if let Ok(updated) = self.plane.get_operation(&caller, &id) {
                        self.overlay = Some(Overlay::OperationDetail(updated));
                        keep = false;
                    }
                }
                _ => {}
            },
            Overlay::Operations(list) => match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Up | KeyCode::Char('k') => {
                    list.selected = list.selected.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if list.selected + 1 < list.operations.len() {
                        list.selected += 1;
                    }
                }
                KeyCode::Char('x') => {
                    if let Some(id) = list
                        .operations
                        .get(list.selected)
                        .map(|status| status.id.clone())
                    {
                        let caller = self.caller.clone();
                        match self.plane.cancel_operation(&caller, &id) {
                            Ok(_) => {
                                let _ = self.open_operations();
                                keep = false;
                            }
                            Err(error) => {
                                self.show_error(&error);
                            }
                        }
                    }
                }
                KeyCode::Enter => {
                    if let Some(selected) = list.operations.get(list.selected) {
                        let id = selected.id.clone();
                        let caller = self.caller.clone();
                        match self.plane.get_operation(&caller, &id) {
                            Ok(status) => {
                                self.overlay = Some(Overlay::OperationDetail(status));
                                keep = false;
                            }
                            Err(error) => {
                                self.show_error(&error);
                            }
                        }
                    }
                }
                _ => {}
            },
            Overlay::Capabilities(picker) => match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::Up | KeyCode::Char('k') => {
                    picker.selected = picker.selected.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if picker.selected + 1 < picker.capabilities.len() {
                        picker.selected += 1;
                    }
                }
                KeyCode::Enter => {
                    if let Some(capability) = picker.capabilities.get(picker.selected) {
                        let id = capability.id.clone();
                        let _ = self.open_schema_form(&id);
                        return true;
                    }
                }
                _ => {}
            },
            Overlay::Choice(state) => {
                if key.code == KeyCode::Esc && !state.setting_filter() {
                    keep = false;
                } else if key.code == KeyCode::Enter && !state.setting_filter() {
                    if let Some(value) = state.selected_value() {
                        let field_id = state.field_id.clone();
                        keep = false;
                        self.commit_choice_field(&field_id, &value);
                    }
                } else {
                    state.handle_key(&key);
                }
            }
            Overlay::Calendar(state) => {
                let outcome = state.model.handle_key(&key);
                match outcome {
                    CalendarOutcome::Confirmed => {
                        let date = state.model.selected.to_string();
                        let time = state.model.time.to_string();
                        let date_field = state.date_field.clone();
                        let time_field = state.time_field.clone();
                        keep = false;
                        self.commit_calendar_choice(&date_field, &time_field, &date, &time);
                    }
                    CalendarOutcome::Cancelled => keep = false,
                    CalendarOutcome::None | CalendarOutcome::Changed => {}
                }
            }
            Overlay::Schema(state) => match key.code {
                KeyCode::Esc => keep = false,
                KeyCode::BackTab => {
                    move_schema_focus(state, -1);
                }
                KeyCode::Tab => {
                    move_schema_focus(state, 1);
                }
                KeyCode::Up if schema_focused_multiline(state) => {
                    schema_forward_key(state, &key);
                }
                KeyCode::Down if schema_focused_multiline(state) => {
                    schema_forward_key(state, &key);
                }
                KeyCode::Up => move_schema_focus(state, -1),
                KeyCode::Down => move_schema_focus(state, 1),
                KeyCode::Enter | KeyCode::Char(' ')
                    if key.code == KeyCode::Enter || state.focus >= state.form.fields.len() =>
                {
                    if state.focus >= state.form.fields.len() {
                        let (valid, arguments) = match state.form.validate() {
                            Ok(arguments) => (true, Some(arguments)),
                            Err(_) => (false, None),
                        };
                        if valid
                            && let Some(arguments) = arguments
                            && self.submit_schema_form(&state.form.capability, arguments)
                        {
                            keep = false;
                        }
                    } else {
                        move_schema_focus(state, 1);
                    }
                }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Ok(arguments) = state.form.validate()
                        && self.submit_schema_form(&state.form.capability, arguments)
                    {
                        keep = false;
                    }
                }
                _ => {
                    if state.focus < state.form.fields.len() {
                        schema_forward_key(state, &key);
                    }
                }
            },
        }
        if keep && self.overlay.is_none() {
            self.overlay = Some(overlay);
        }
        true
    }

    fn submit_schema_form(&mut self, capability: &str, arguments: Value) -> bool {
        let Some(session) = (match &self.screen {
            Screen::Page(page) => Some(page.session.clone()),
            Screen::Browser => None,
        }) else {
            let error = ProtocolError::new(ErrorCode::Unavailable, "no active page");
            self.show_error(&error);
            return false;
        };
        let caller = self.caller.clone();
        match self.plane.invoke(&caller, &session, capability, &arguments) {
            Ok(result) => {
                self.handle_invoke_result(capability, result, false);
                true
            }
            Err(error) => {
                self.show_error(&error);
                false
            }
        }
    }

    fn cancel_page(&mut self) {
        let old = std::mem::replace(&mut self.screen, Screen::Browser);
        if let Screen::Page(page) = old {
            self.park_or_close_page(page);
        }
    }

    fn open_search(&mut self) {
        let hits = self.navigation.search("");
        self.overlay = Some(Overlay::Search(Box::new(SearchState::new(
            hits, self.theme,
        ))));
    }

    fn activate_search_hit(&mut self, hit: SearchHit) {
        match hit {
            SearchHit::Page { class, page, .. } => {
                let _ = self.open_page(&class, &page);
            }
            SearchHit::Class { class, .. } => {
                if let Some(page) = self
                    .navigation
                    .first_page(&class)
                    .map(|page| page.id.clone())
                {
                    let _ = self.open_page(&class, &page);
                }
            }
            SearchHit::Capability {
                class, capability, ..
            } => {
                if let Some(page) = self
                    .navigation
                    .first_page(&class)
                    .map(|page| page.id.clone())
                    && self.open_page(&class, &page).is_ok()
                {
                    let _ = self.open_schema_form(&capability);
                }
            }
            SearchHit::Extension { .. } => {}
        }
    }

    /// Update the number of tree rows visible in the sidebar and keep the cursor in view.
    pub(crate) fn set_nav_viewport_height(&mut self, height: usize) {
        self.nav_viewport_height = height.max(1);
        self.clamp_nav_selection();
    }

    fn clamp_nav_selection(&mut self) {
        let rows = self.navigation.rows();
        let row_count = rows.len();
        if row_count == 0 {
            self.nav_cursor = 0;
            self.nav_scroll = 0;
            return;
        }
        if self.nav_cursor >= row_count {
            self.nav_cursor = row_count - 1;
        }
        if rows.get(self.nav_cursor).is_some_and(|row| row.disabled)
            && let Some(index) = seek_selectable(&rows, self.nav_cursor, 1)
        {
            self.nav_cursor = index;
        }
        self.ensure_nav_cursor_visible();
    }

    fn ensure_nav_cursor_visible(&mut self) {
        let row_count = self.navigation.rows().len();
        if row_count == 0 {
            self.nav_cursor = 0;
            self.nav_scroll = 0;
            return;
        }
        let page = self.nav_viewport_height.max(1);
        let max_scroll = row_count.saturating_sub(page);
        if self.nav_cursor < self.nav_scroll {
            self.nav_scroll = self.nav_cursor;
        } else if self.nav_cursor >= self.nav_scroll.saturating_add(page) {
            self.nav_scroll = self.nav_cursor + 1 - page;
        }
        self.nav_scroll = self.nav_scroll.min(max_scroll);
    }

    fn step_nav_cursor(&mut self, delta: isize) {
        let rows = self.navigation.rows();
        let row_count = rows.len();
        if row_count == 0 {
            self.nav_cursor = 0;
            self.nav_scroll = 0;
            return;
        }
        let current = self.nav_cursor.min(row_count - 1);
        let start = if delta < 0 {
            if current == 0 {
                row_count - 1
            } else {
                current - 1
            }
        } else if current + 1 >= row_count {
            0
        } else {
            current + 1
        };
        self.nav_cursor = seek_selectable(&rows, start, delta).unwrap_or(current);
        self.ensure_nav_cursor_visible();
    }

    fn page_nav_cursor(&mut self, direction: isize) {
        let rows = self.navigation.rows();
        let row_count = rows.len();
        if row_count == 0 {
            self.nav_cursor = 0;
            self.nav_scroll = 0;
            return;
        }
        let page = self.nav_viewport_height.max(1);
        let max_scroll = row_count.saturating_sub(page);
        let current = self.nav_cursor.min(row_count - 1);
        let (target, scroll) = if direction < 0 {
            (
                current.saturating_sub(page),
                self.nav_scroll.saturating_sub(page),
            )
        } else {
            (
                current.saturating_add(page).min(row_count - 1),
                self.nav_scroll.saturating_add(page).min(max_scroll),
            )
        };
        if let Some(index) = seek_selectable(&rows, target, direction) {
            self.nav_cursor = index;
        }
        self.nav_scroll = scroll;
        self.ensure_nav_cursor_visible();
    }

    fn activate_nav_cursor(&mut self) {
        let Some(row) = self.navigation.rows().get(self.nav_cursor).cloned() else {
            return;
        };
        if row.disabled {
            return;
        }
        match row.kind {
            NavRowKind::Page {
                category,
                class,
                page,
            } => {
                let (class_id, page_id) = {
                    let category = &self.navigation.categories[category];
                    let class = &category.classes[class];
                    (class.id.clone(), class.pages[page].id.clone())
                };
                let _ = self.open_page(&class_id, &page_id);
            }
            NavRowKind::Class { category, class } => {
                let (class_id, first_page) = {
                    let class = &self.navigation.categories[category].classes[class];
                    (
                        class.id.clone(),
                        class.pages.first().map(|page| page.id.clone()),
                    )
                };
                if let Some(page_id) = first_page {
                    let _ = self.open_page(&class_id, &page_id);
                }
            }
            NavRowKind::Category { .. } | NavRowKind::Extension { .. } => {}
        }
    }

    fn current_focus(&self) -> Option<FocusItem> {
        match &self.screen {
            Screen::Page(page) => page.focusables.get(page.focus).cloned(),
            Screen::Browser => None,
        }
    }

    fn focused_text_control(&self) -> bool {
        let Some(FocusItem::Field(id)) = self.current_focus() else {
            return false;
        };
        let Screen::Page(page) = &self.screen else {
            return false;
        };
        page.fields.get(&id).is_some_and(|field| {
            matches!(
                field.control,
                FieldControl::Text { .. }
                    | FieldControl::Secret { .. }
                    | FieldControl::Numeric { .. }
                    | FieldControl::Multiline { .. }
                    | FieldControl::Json { .. }
            )
        })
    }

    fn focused_is_multiline(&self) -> bool {
        let Some(FocusItem::Field(id)) = self.current_focus() else {
            return false;
        };
        let Screen::Page(page) = &self.screen else {
            return false;
        };
        page.fields.get(&id).is_some_and(|field| {
            matches!(
                field.control,
                FieldControl::Multiline { .. } | FieldControl::Json { .. }
            )
        })
    }

    fn move_focus(&mut self, delta: isize) {
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        if page.focusables.is_empty() {
            return;
        }
        let old = page.focusables.get(page.focus).cloned();
        if let Some(FocusItem::Field(id)) = old
            && let Some(field) = page.fields.get_mut(&id)
        {
            field.control.blur();
        }
        let len = page.focusables.len() as isize;
        let next = (page.focus as isize + delta).rem_euclid(len) as usize;
        page.focus = next;
        if let Some(FocusItem::Field(id)) = page.focusables.get(page.focus).cloned()
            && let Some(field) = page.fields.get_mut(&id)
        {
            field.control.focus();
        }
    }

    fn handle_focused_list_key(&mut self, key: &KeyEvent) -> bool {
        let Some(FocusItem::Field(id)) = self.current_focus() else {
            return false;
        };
        let Screen::Page(page) = &self.screen else {
            return false;
        };
        let Some(field) = page.fields.get(&id) else {
            return false;
        };
        let FieldControl::ChoiceList { options, selected } = &field.control else {
            return false;
        };
        if options.is_empty() {
            return false;
        }
        let delta = match key.code {
            KeyCode::Up | KeyCode::Left | KeyCode::Char('k') => Some(-1isize),
            KeyCode::Down | KeyCode::Right | KeyCode::Char('j') => Some(1),
            KeyCode::Home => Some(-(*selected as isize)),
            KeyCode::End => Some(options.len().saturating_sub(1) as isize - *selected as isize),
            _ => None,
        };
        if let Some(delta) = delta {
            if find_node(&page.view, &id).is_some_and(|node| {
                node.extensions
                    .get(raven_setup::sdk::view::PREVIEW_EXTENSION)
                    == Some(&Value::Bool(true))
            }) {
                let next = (*selected as isize + delta).rem_euclid(options.len() as isize) as usize;
                if next == *selected {
                    return true;
                }
                let Some(binding) = field.binding.clone() else {
                    return true;
                };
                let args = binding.arguments(Value::String(options[next].clone()));
                let session = page.session.clone();
                // Flush the old selection's dependent fields before changing
                // the list. Reload them from the new draft after preview.
                let update = (|| {
                    self.flush_active_page_edits(false)?;
                    self.plane
                        .preview(&self.caller, &session, &binding.capability, &args)?;
                    self.plane
                        .invoke(&self.caller, &session, &binding.capability, &args)?;
                    self.reload_page(true)
                })();
                if let Err(error) = update {
                    self.show_error(&error);
                }
                return true;
            }
            if let Screen::Page(page) = &mut self.screen
                && let Some(field) = page.fields.get_mut(&id)
                && let FieldControl::ChoiceList { options, selected } = &mut field.control
                && !options.is_empty()
            {
                *selected =
                    (*selected as isize + delta).rem_euclid(options.len() as isize) as usize;
                field.error = None;
            }
            return true;
        }
        match key.code {
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.commit_field(&id);
                true
            }
            _ => false,
        }
    }

    fn handle_focused_dropdown_key(&mut self, key: &KeyEvent) -> bool {
        enum Action {
            Ignore,
            Move(isize),
            Close,
            Confirm,
            CloseAndMove(isize),
        }
        let Some(FocusItem::Field(id)) = self.current_focus() else {
            return false;
        };
        let Screen::Page(page) = &self.screen else {
            return false;
        };
        let Some(field) = page.fields.get(&id) else {
            return false;
        };
        if !field.control.is_dropdown() {
            return false;
        }
        if !field.control.dropdown_open() {
            return match key.code {
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if let Screen::Page(page) = &mut self.screen
                        && let Some(field) = page.fields.get_mut(&id)
                    {
                        field.control.open_dropdown();
                        field.error = None;
                    }
                    true
                }
                _ => false,
            };
        }
        let action = match key.code {
            KeyCode::Up => Action::Move(-1),
            KeyCode::Down => Action::Move(1),
            KeyCode::Enter | KeyCode::Char(' ') => Action::Confirm,
            KeyCode::Esc => Action::Close,
            KeyCode::Tab => Action::CloseAndMove(1),
            KeyCode::BackTab => Action::CloseAndMove(-1),
            _ => Action::Ignore,
        };
        match action {
            Action::Ignore => true,
            Action::Move(delta) => {
                if let Screen::Page(page) = &mut self.screen
                    && let Some(field) = page.fields.get_mut(&id)
                {
                    field.control.move_dropdown_highlight(delta);
                }
                true
            }
            Action::Close => {
                if let Screen::Page(page) = &mut self.screen
                    && let Some(field) = page.fields.get_mut(&id)
                {
                    field.control.close_dropdown();
                }
                true
            }
            Action::Confirm => {
                let refresh = matches!(&self.screen,Screen::Page(page) if find_node(&page.view,&id)
                    .is_some_and(|node|node.extensions.get(raven_setup::sdk::view::DRAFT_ACTION_EXTENSION)==Some(&Value::Bool(true))));
                if refresh && let Err(error) = self.flush_active_page_edits(false) {
                    self.show_error(&error);
                    return true;
                }
                if let Screen::Page(page) = &mut self.screen
                    && let Some(field) = page.fields.get_mut(&id)
                {
                    let previous = field.control.text();
                    field.control.confirm_dropdown();
                    field.error = None;
                    if previous != field.control.text()
                        && find_node(&page.view, &id).is_some_and(|node| {
                            node.extensions
                                .get(raven_setup::sdk::view::PREVIEW_EXTENSION)
                                == Some(&Value::Bool(true))
                        })
                    {
                        let Ok(Some((capability, args))) = field.commit_arguments() else {
                            field.control.set_text(&previous);
                            return true;
                        };
                        if let Err(error) =
                            self.plane
                                .preview(&self.caller, &page.session, &capability, &args)
                        {
                            field.control.set_text(&previous);
                            self.show_error(&error);
                            return true;
                        }
                    }
                }
                if refresh {
                    if let Err(error) = self.flush_active_page_edits(true) {
                        self.show_error(&error);
                    }
                } else {
                    self.commit_field(&id);
                }
                true
            }
            Action::CloseAndMove(delta) => {
                if let Screen::Page(page) = &mut self.screen
                    && let Some(field) = page.fields.get_mut(&id)
                {
                    field.control.close_dropdown();
                }
                self.move_focus(delta);
                true
            }
        }
    }

    fn forward_focus_key(&mut self, key: &KeyEvent) {
        let Some(FocusItem::Field(id)) = self.current_focus() else {
            return;
        };
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        if let Some(field) = page.fields.get_mut(&id) {
            field.error = None;
            let live = find_node(&page.view, &id).is_some_and(|node| {
                node.extensions
                    .get(raven_setup::sdk::view::PREVIEW_EXTENSION)
                    == Some(&Value::Bool(true))
            });
            let before = live.then(|| field.control.text());
            if !field.control.handle_key(key) {
                return;
            }
            if let Some(previous) = before
                && previous != field.control.text()
            {
                let Ok(Some((capability, args))) = field.commit_arguments() else {
                    field.control.set_text(&previous);
                    return;
                };
                if let Err(error) =
                    self.plane
                        .preview(&self.caller, &page.session, &capability, &args)
                {
                    field.control.set_text(&previous);
                    self.show_error(&error);
                } else if find_node(&page.view, &id).is_some_and(|node| {
                    node.extensions
                        .get(raven_setup::sdk::view::DRAFT_ACTION_EXTENSION)
                        == Some(&Value::Bool(true))
                }) && let Err(error) = self.flush_active_page_edits(true)
                {
                    self.show_error(&error);
                }
            }
        }
    }

    fn discard_active_page(&mut self) {
        if !self.active_page_dirty() {
            return;
        }
        let caller = self.caller.clone();
        let (session, baseline) = match &self.screen {
            Screen::Page(page) => (page.session.clone(), page.baseline_state.clone()),
            Screen::Browser => return,
        };
        if let Err(error) = self.plane.reset_session_draft(&caller, &session, baseline) {
            self.show_error(&error);
            return;
        }
        if let Screen::Page(page) = &mut self.screen {
            page.pending_toggles.clear();
        }
        if let Err(error) = self.reload_page(true) {
            self.show_error(&error);
        } else {
            self.reset_active_baseline();
        }
    }

    fn scroll_page(&mut self, delta: isize) {
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        page.scroll = page.scroll.saturating_add_signed(delta);
    }

    fn handle_up_down(&mut self, delta: isize) {
        if let Some(FocusItem::Selection(id)) = self.current_focus() {
            self.move_selection(&id, delta);
        } else {
            self.move_focus(delta);
        }
    }

    pub(crate) fn page_has_tabs(&self) -> bool {
        let Screen::Page(page) = &self.screen else {
            return false;
        };
        find_tabs_node(&page.view.nodes).is_some()
    }

    fn switch_tabs(&mut self, delta: isize) -> bool {
        let Screen::Page(page) = &self.screen else {
            return false;
        };
        if page.dialog_open {
            return false;
        }
        let Some(node) = find_tabs_node(&page.view.nodes) else {
            return false;
        };
        let Some(binding) = FieldBinding::from_node(node) else {
            return false;
        };
        let options: Vec<String> = node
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
        if options.len() < 2 {
            return false;
        }
        let current = node
            .value
            .as_ref()
            .and_then(Value::as_str)
            .and_then(|value| options.iter().position(|option| option == value))
            .unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(options.len() as isize) as usize;
        let arguments = binding.arguments(json!(options[next]));
        let capability = binding.capability;
        let session = page.session.clone();
        let caller = self.caller.clone();
        // Establish the edited draft before absorbing the tab-only change.
        if let Err(error) = self.flush_active_page_edits(true) {
            self.show_error(&error);
            return false;
        }
        match self
            .plane
            .invoke(&caller, &session, &capability, &arguments)
        {
            Ok(result) => {
                self.handle_invoke_result_with_format(
                    &capability,
                    result,
                    true,
                    ResultFormat::Plain,
                    None,
                );
                true
            }
            Err(error) => {
                self.show_error(&error);
                false
            }
        }
    }

    fn dialog_cancel_action(&self) -> Option<String> {
        let Screen::Page(page) = &self.screen else {
            return None;
        };
        find_dialog_action(&page.view.nodes)
    }

    fn field_is_ephemeral(&self, id: &str) -> bool {
        let Screen::Page(page) = &self.screen else {
            return false;
        };
        find_node(&page.view, id)
            .and_then(|node| node.extensions.get(EPHEMERAL_EXTENSION))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn open_calendar_for_field(&mut self, id: &str) -> bool {
        let Screen::Page(page) = &self.screen else {
            return false;
        };
        let Some(node) = find_node(&page.view, id) else {
            return false;
        };
        let Some(picker) = PickerBinding::from_node(node) else {
            return false;
        };
        let field_text = |field_id: &str| {
            page.fields
                .get(field_id)
                .map(|field| field.control.text())
                .unwrap_or_default()
        };
        let date_text = field_text(&picker.date_field);
        let time_text = field_text(&picker.time_field);
        let parsed_date = date_text.parse::<CalendarDate>().ok();
        let today = picker
            .today
            .as_deref()
            .and_then(|value| value.parse::<CalendarDate>().ok())
            .or(parsed_date)
            .unwrap_or(CalendarDate {
                year: 1970,
                month: 1,
                day: 1,
            });
        let date = parsed_date.unwrap_or(today);
        let time = time_text.parse::<CalendarTime>().unwrap_or(CalendarTime {
            hour: 0,
            minute: 0,
            second: 0,
        });
        let mut model = CalendarModel::new(date, today, time);
        if let Some(timezone) = picker
            .context_field
            .as_ref()
            .map(|field_id| field_text(field_id))
            .filter(|value| !value.trim().is_empty())
        {
            model = model.with_timezone(timezone);
        }
        model.styles = calendar_styles(self.theme);
        let date_field = picker.date_field;
        let time_field = picker.time_field;
        self.overlay = Some(Overlay::Calendar(CalendarOverlayState {
            origin_field: id.to_owned(),
            date_field,
            time_field,
            model,
        }));
        true
    }

    fn commit_calendar_choice(
        &mut self,
        date_field: &str,
        time_field: &str,
        date: &str,
        time: &str,
    ) {
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        for (field_id, value) in [(date_field, date), (time_field, time)] {
            if let Some(field) = page.fields.get_mut(field_id) {
                field.control.set_text(value);
                field.error = None;
            }
        }
    }

    fn open_choice_for_field(&mut self, id: &str) -> bool {
        let Screen::Page(page) = &self.screen else {
            return false;
        };
        let Some(field) = page.fields.get(id) else {
            return false;
        };
        let FieldControl::Choice { radio } = &field.control else {
            return false;
        };
        if radio.options.len() <= 8 {
            return false;
        }
        let options = radio.options.clone();
        let selected = radio
            .options
            .get(radio.selected)
            .cloned()
            .unwrap_or_default();
        let title = field.label.clone();
        self.overlay = Some(Overlay::Choice(Box::new(ChoicePickerState::new(
            id, title, options, &selected, self.theme,
        ))));
        true
    }

    fn commit_choice_field(&mut self, field_id: &str, value: &str) {
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        if let Some(field) = page.fields.get_mut(field_id) {
            field.control.set_text(value);
            field.error = None;
        }
    }

    fn commit_field(&mut self, id: &str) {
        if let Screen::Page(page) = &self.screen
            && let Some((action, _)) = page.fields.get(id).and_then(|f| f.slider_action.clone())
        {
            self.invoke_action(&action);
            return;
        }
        if self.open_choice_for_field(id) {
            return;
        }
        if self.open_calendar_for_field(id) {
            return;
        }
        let outcome = {
            let Screen::Page(page) = &mut self.screen else {
                return;
            };
            let Some(field) = page.fields.get_mut(id) else {
                return;
            };
            field.commit_arguments()
        };
        let Ok(Some((capability, arguments))) = outcome else {
            return;
        };
        // Normal form edits stay local until Apply. Only explicitly ephemeral view
        // state (such as a filter) commits to the module on Enter.
        if !self.field_is_ephemeral(id) {
            return;
        }
        let session = match &self.screen {
            Screen::Page(page) => page.session.clone(),
            Screen::Browser => return,
        };
        let caller = self.caller.clone();
        match self
            .plane
            .invoke(&caller, &session, &capability, &arguments)
        {
            Ok(result) => self.handle_invoke_result(&capability, result, true),
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn selection_context(
        &self,
        node_id: &str,
    ) -> Option<(SelectionBinding, Vec<String>, String, String)> {
        let Screen::Page(page) = &self.screen else {
            return None;
        };
        let node = find_node(&page.view, node_id)?;
        let binding = SelectionBinding::from_node(node)?;
        let keys = selection_keys(node, &binding);
        let title = node
            .label
            .clone()
            .or_else(|| node.title.clone())
            .unwrap_or_default();
        Some((binding, keys, page.session.clone(), title))
    }

    fn move_selection(&mut self, node_id: &str, delta: isize) {
        let Some((binding, keys, _session, _title)) = self.selection_context(node_id) else {
            return;
        };
        if keys.is_empty() {
            return;
        }
        let current = binding
            .selected
            .as_deref()
            .and_then(|selected| keys.iter().position(|key| key == selected))
            .unwrap_or(0);
        let next = (current as isize + delta).clamp(0, keys.len() as isize - 1) as usize;
        if next == current && binding.selected.as_deref() == Some(keys[next].as_str()) {
            return;
        }
        self.set_local_selection(node_id, &keys[next]);
    }

    fn set_local_selection(&mut self, node_id: &str, key: &str) {
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        if let Some(node) = find_node_mut(&mut page.view.nodes, node_id) {
            set_node_selected(node, key);
        }
    }

    fn move_ability_column(&mut self, node_id: &str, delta: isize) {
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        let Some(node) = find_node(&page.view, node_id) else {
            return;
        };
        let Some(abilities) = Abilities::from_node(node) else {
            return;
        };
        let columns = abilities.focusable_columns();
        if columns.is_empty() {
            return;
        }
        let current = page
            .grid_columns
            .get(node_id)
            .copied()
            .unwrap_or(0)
            .min(columns.len() - 1);
        let next = (current as isize + delta).rem_euclid(columns.len() as isize) as usize;
        page.grid_columns.insert(node_id.to_owned(), next);
    }

    fn toggle_ability_cell(&mut self, node_id: &str) {
        let Some((binding, keys, _session, _title)) = self.selection_context(node_id) else {
            return;
        };
        let Some(key) = binding
            .selected
            .clone()
            .filter(|selected| keys.iter().any(|candidate| candidate == selected))
            .or_else(|| keys.first().cloned())
        else {
            return;
        };
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        let Some(node) = find_node(&page.view, node_id) else {
            return;
        };
        let Some(abilities) = Abilities::from_node(node) else {
            return;
        };
        let focus = page.grid_columns.get(node_id).copied().unwrap_or(0);
        let Some(column_index) = abilities.focused_column(focus) else {
            return;
        };
        let Some(column) = abilities.checkbox_column(column_index) else {
            return;
        };
        let Some(toggle) = column.toggle.clone() else {
            return;
        };
        let data = table_data(node);
        let Some(row) = data.rows.iter().find(|row| {
            row.get(binding.key_column)
                .is_some_and(|cell| cell.text == key)
        }) else {
            return;
        };
        let checked = row
            .get(column_index)
            .and_then(|cell| cell.checked)
            .unwrap_or(false);
        let new_checked = !checked;
        let arguments = toggle.resolve(&key, new_checked);
        let capability = toggle.capability.clone();
        let tone = if new_checked {
            &column.on_tone
        } else {
            &column.off_tone
        };
        let tone = (tone != "normal").then(|| tone.clone());
        let baseline_checked = find_node(&page.baseline_view, node_id)
            .and_then(|node| table_row_cell_checked(node, binding.key_column, &key, column_index));
        if let Some(node) = find_node_mut(&mut page.view.nodes, node_id) {
            set_table_cell_checkbox(
                node,
                binding.key_column,
                &key,
                column_index,
                new_checked,
                tone.as_deref(),
            );
        }
        let existing = page.pending_toggles.iter().position(|pending| {
            pending.node_id == node_id
                && pending.row_key == key
                && pending.column_index == column_index
        });
        if baseline_checked == Some(new_checked) {
            if let Some(index) = existing {
                page.pending_toggles.remove(index);
            }
        } else if let Some(index) = existing {
            let pending = &mut page.pending_toggles[index];
            pending.checked = new_checked;
            pending.tone = tone;
            pending.capability = capability;
            pending.arguments = arguments;
        } else {
            page.pending_toggles.push(PendingToggle {
                node_id: node_id.to_owned(),
                row_key: key,
                key_column: binding.key_column,
                column_index,
                checked: new_checked,
                tone,
                capability,
                arguments,
            });
        }
    }

    fn delete_selected_row(&mut self, node_id: &str) {
        let Some((binding, keys, session, _heading)) = self.selection_context(node_id) else {
            return;
        };
        let Screen::Page(page) = &self.screen else {
            return;
        };
        let Some(node) = find_node(&page.view, node_id) else {
            return;
        };
        let Some((capability, argument, mut arguments)) = delete_binding(node) else {
            return;
        };
        let Some(key) = binding
            .selected
            .clone()
            .filter(|selected| keys.iter().any(|candidate| candidate == selected))
            .or_else(|| keys.first().cloned())
        else {
            return;
        };
        arguments.insert(argument, json!(key));
        let caller = self.caller.clone();
        match self
            .plane
            .invoke(&caller, &session, &capability, &Value::Object(arguments))
        {
            Ok(result) => {
                self.handle_invoke_result_with_format(
                    &capability,
                    result,
                    true,
                    ResultFormat::Plain,
                    None,
                );
            }
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn open_selection_info(&mut self, node_id: &str) {
        let Some((binding, keys, session, heading)) = self.selection_context(node_id) else {
            return;
        };
        let (capability, argument, format, clear_dirty) =
            if let Some(capability) = binding.info_capability.clone() {
                (
                    capability,
                    binding.info_argument.clone(),
                    binding.info_format,
                    false,
                )
            } else if let Some(capability) = binding.capability.clone() {
                (
                    capability,
                    binding.argument.clone(),
                    ResultFormat::Plain,
                    true,
                )
            } else {
                return;
            };
        let Some(key) = binding
            .selected
            .clone()
            .filter(|selected| keys.iter().any(|candidate| candidate == selected))
            .or_else(|| keys.first().cloned())
        else {
            self.show_error(&ProtocolError::new(
                ErrorCode::Usage,
                "no row is available for selection",
            ));
            return;
        };
        let arguments = binding.arguments(&argument, key.clone());
        let title = if heading.trim().is_empty() {
            key
        } else {
            format!("{} · {key}", heading.trim())
        };
        let caller = self.caller.clone();
        match self
            .plane
            .invoke(&caller, &session, &capability, &arguments)
        {
            Ok(result) => {
                self.handle_invoke_result_with_format(
                    &capability,
                    result,
                    clear_dirty,
                    format,
                    Some(title),
                );
            }
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn invoke_action(&mut self, id: &str) {
        let is_apply = match &self.screen {
            Screen::Page(page) => find_node(&page.view, id)
                .and_then(|node| node.extensions.get(APPLY_ACTION_EXTENSION))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            Screen::Browser => false,
        };
        if is_apply {
            if let Err(error) = self.flush_active_page_edits(false) {
                self.show_error(&error);
                return;
            }
            let session = match &self.screen {
                Screen::Page(page) => page.session.clone(),
                Screen::Browser => return,
            };
            let caller = self.caller.clone();
            self.apply_immediate_action(&caller, &session);
            return;
        }
        let Some((capability, arguments, immediate, format, label)) = (match &self.screen {
            Screen::Page(page) => find_node(&page.view, id).and_then(|node| {
                node.action.as_ref().map(|action| {
                    let immediate = node
                        .extensions
                        .get(IMMEDIATE_ACTION_EXTENSION)
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let format = ResultFormat::from_node(node);
                    let label = node
                        .title
                        .clone()
                        .or_else(|| node.label.clone())
                        .unwrap_or_else(|| id.to_owned());
                    (
                        action.capability.clone(),
                        action.arguments.clone().unwrap_or_else(|| json!({})),
                        immediate,
                        format,
                        label,
                    )
                })
            }),
            Screen::Browser => None,
        }) else {
            self.show_error(&ProtocolError::new(
                ErrorCode::Usage,
                format!("action `{id}` has no binding"),
            ));
            return;
        };
        let draft_action = matches!(&self.screen,Screen::Page(page) if find_node(&page.view,id)
            .is_some_and(|node|node.extensions.get(raven_setup::sdk::view::DRAFT_ACTION_EXTENSION)==Some(&Value::Bool(true))));
        if let Screen::Page(page) = &self.screen
            && find_node(&page.view, id).is_some_and(|node| {
                node.extensions
                    .get(raven_setup::sdk::view::PREVIEW_EXTENSION)
                    == Some(&Value::Bool(true))
            })
        {
            if let Err(error) =
                self.plane
                    .preview(&self.caller, &page.session, &capability, &arguments)
            {
                self.show_error(&error);
                return;
            } else if page
                .fields
                .values()
                .any(|f| f.slider_action.as_ref().is_some_and(|(key, _)| key == id))
            {
                self.refresh_action_captions(true);
            }
            if !draft_action {
                return;
            }
        }
        let kind = match &self.screen {
            Screen::Page(page) => capability_kind(&page.capabilities, &capability),
            Screen::Browser => None,
        };
        let dialog_cancel = matches!(&self.screen, Screen::Page(page) if find_node(&page.view, id)
            .and_then(|node| node.extensions.get(DIALOG_CANCEL_EXTENSION))
            .and_then(Value::as_bool)
            .unwrap_or(false));
        if !dialog_cancel
            && (immediate || !matches!(kind, Some(CapabilityKind::Query) | None))
            && let Err(error) = self.flush_active_page_edits(true)
        {
            self.show_error(&error);
            return;
        }
        let session = match &self.screen {
            Screen::Page(page) => page.session.clone(),
            Screen::Browser => return,
        };
        let caller = self.caller.clone();
        let result = match self
            .plane
            .invoke(&caller, &session, &capability, &arguments)
        {
            Ok(result) => result,
            Err(error) => {
                self.show_error(&error);
                return;
            }
        };
        if let Some(operation_id) = result.operation_id.clone() {
            match self.plane.get_operation(&caller, &operation_id) {
                Ok(status) => {
                    self.overlay = Some(Overlay::OperationDetail(status));
                }
                Err(error) => {
                    self.show_error(&error);
                }
            }
            return;
        }
        let is_query = matches!(kind, Some(CapabilityKind::Query))
            || (kind.is_none() && result.result.is_some() && result.draft_revision.is_none());
        if is_query {
            self.show_query_result(&capability, &result, format, Some(label));
            return;
        }
        if !immediate {
            self.handle_mutation_reload(!draft_action);
            return;
        }
        self.apply_immediate_action(&caller, &session);
    }

    fn flush_active_page_edits(&mut self, refresh: bool) -> Result<(), ProtocolError> {
        let caller = self.caller.clone();
        let capabilities = self.capabilities.clone();
        let Screen::Page(page) = &mut self.screen else {
            return Ok(());
        };
        flush_page_edits(&mut self.plane, &caller, &capabilities, page, refresh)
    }

    fn apply_immediate_action(&mut self, caller: &Caller, session: &str) {
        let plan = match self.plane.plan(caller, session) {
            Ok(plan) => plan,
            Err(error) => {
                self.show_error(&error);
                return;
            }
        };
        if plan.steps.is_empty() {
            if let Err(error) = self.reload_page(true) {
                self.show_error(&error);
            } else {
                self.reset_active_baseline();
            }
            self.refresh_after_apply();
            return;
        }
        match self.plane.apply(
            caller,
            session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        ) {
            Ok(applied) => {
                let summary = self
                    .plane
                    .transaction_get(caller, &applied.transaction_id)
                    .ok();
                if let Err(error) = self.reload_page(true) {
                    self.show_error(&error);
                    return;
                }
                self.reset_active_baseline();
                self.refresh_after_apply();
                if let Some(summary) = summary
                    && summary.state != TransactionState::Committed
                {
                    self.overlay = Some(Overlay::TransactionDetail(summary));
                }
            }
            Err(error) => {
                let _ = self.reload_page(true);
                self.reset_active_baseline();
                self.refresh_after_apply();
                self.show_error(&error);
            }
        }
    }

    fn handle_mutation_reload(&mut self, clear_dirty: bool) {
        match self.reload_page(true) {
            Ok(()) => {
                if clear_dirty {
                    self.reset_active_baseline();
                }
            }
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn handle_ephemeral_mutation_reload(&mut self) {
        let old_state = match &self.screen {
            Screen::Page(page) => Some(page.view_result.state.clone()),
            Screen::Browser => None,
        };
        match self.reload_page(true) {
            Ok(()) => {
                if let Some(old_state) = old_state
                    && let Screen::Page(page) = &mut self.screen
                {
                    absorb_view_state(
                        &mut page.baseline_state,
                        &old_state,
                        &page.view_result.state,
                    );
                    let fields = field_values(&page.fields);
                    page.baseline_fields = fields.clone();
                    page.synced_fields = fields;
                }
            }
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn show_query_result(
        &mut self,
        capability: &str,
        result: &InvokeResult,
        format: ResultFormat,
        title: Option<String>,
    ) {
        let value = result.result.as_ref().unwrap_or(&Value::Null);
        let body = match format {
            ResultFormat::Markdown => value
                .get("markdown")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned())
                }),
            ResultFormat::Plain => {
                serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned())
            }
        };
        self.overlay = Some(Overlay::Result {
            title: title.unwrap_or_else(|| format!("{capability} result")),
            body,
            format,
            scroll: 0,
        });
    }

    fn handle_invoke_result(&mut self, capability: &str, result: InvokeResult, clear_dirty: bool) {
        self.handle_invoke_result_with_format(
            capability,
            result,
            clear_dirty,
            ResultFormat::Plain,
            None,
        );
    }

    fn handle_invoke_result_with_format(
        &mut self,
        capability: &str,
        result: InvokeResult,
        clear_dirty: bool,
        format: ResultFormat,
        title: Option<String>,
    ) {
        if let Some(operation_id) = result.operation_id.clone() {
            let caller = self.caller.clone();
            match self.plane.get_operation(&caller, &operation_id) {
                Ok(status) => {
                    self.overlay = Some(Overlay::OperationDetail(status));
                }
                Err(error) => {
                    self.show_error(&error);
                }
            }
            return;
        }
        let kind = match &self.screen {
            Screen::Page(page) => capability_kind(&page.capabilities, capability),
            Screen::Browser => None,
        };
        let is_query = matches!(kind, Some(CapabilityKind::Query))
            || (kind.is_none() && result.result.is_some() && result.draft_revision.is_none());
        if is_query {
            self.show_query_result(capability, &result, format, title);
            return;
        }
        if clear_dirty {
            self.handle_ephemeral_mutation_reload();
        } else {
            self.handle_mutation_reload(false);
        }
    }

    fn preview_plan(&mut self) {
        if let Err(error) = self.flush_active_page_edits(true) {
            self.show_error(&error);
            return;
        }
        let session = match &self.screen {
            Screen::Page(page) if page.validation.valid => page.session.clone(),
            Screen::Page(_) => return,
            Screen::Browser => {
                self.show_error(&ProtocolError::new(
                    ErrorCode::Unavailable,
                    "no active page",
                ));
                return;
            }
        };
        let caller = self.caller.clone();
        match self.plane.plan(&caller, &session) {
            Ok(plan) => {
                self.overlay = Some(Overlay::Plan(PlanOverlay { plan }));
            }
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn apply_plan(&mut self, plan: PlanResult) {
        let Some(session) = (match &self.screen {
            Screen::Page(page) => Some(page.session.clone()),
            Screen::Browser => None,
        }) else {
            self.show_error(&ProtocolError::new(
                ErrorCode::Unavailable,
                "no active page",
            ));
            return;
        };
        let caller = self.caller.clone();
        match self.plane.apply(
            &caller,
            &session,
            &plan.plan_id,
            &plan.base_revision,
            &plan.draft_revision,
            None,
        ) {
            Ok(applied) => {
                let transaction_id = applied.transaction_id;
                let summary = self.plane.transaction_get(&caller, &transaction_id).ok();
                let _ = self.reload_page(true);
                self.reset_active_baseline();
                self.refresh_after_apply();
                if let Some(summary) = summary {
                    self.overlay = Some(Overlay::TransactionDetail(summary));
                }
            }
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn reload_page(&mut self, preserve_focus: bool) -> Result<(), ProtocolError> {
        let caller = self.caller.clone();
        let capabilities = self.capabilities.clone();
        let Screen::Page(page) = &mut self.screen else {
            return Err(ProtocolError::new(ErrorCode::Unavailable, "no active page"));
        };
        refresh_page_state(
            &mut self.plane,
            &caller,
            &capabilities,
            page,
            preserve_focus,
        )
    }

    fn open_capability_picker(&mut self) {
        let capabilities = match &self.screen {
            Screen::Page(page) => page.capabilities.clone(),
            Screen::Browser => Vec::new(),
        };
        if capabilities.is_empty() {
            return;
        }
        self.overlay = Some(Overlay::Capabilities(CapabilityPickerState {
            capabilities,
            selected: 0,
        }));
    }

    fn selected_transaction_id(&self) -> Option<String> {
        match &self.overlay {
            Some(Overlay::TransactionDetail(summary)) => Some(summary.transaction_id.clone()),
            Some(Overlay::Transactions(list)) => list
                .transactions
                .get(list.selected)
                .map(|summary| summary.transaction_id.clone()),
            _ => None,
        }
    }

    fn selected_operation_id(&self) -> Option<String> {
        match &self.overlay {
            Some(Overlay::OperationDetail(status)) => Some(status.id.clone()),
            Some(Overlay::Operations(list)) => list
                .operations
                .get(list.selected)
                .map(|status| status.id.clone()),
            _ => None,
        }
    }

    fn confirm_transaction(&mut self, id: &str) {
        let caller = self.caller.clone();
        match self.plane.confirm(&caller, id) {
            Ok(summary) => {
                self.overlay = Some(Overlay::TransactionDetail(summary));
                let _ = self.reload_page(true);
                self.refresh_after_apply();
            }
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn rollback_transaction(&mut self, id: &str) {
        let caller = self.caller.clone();
        let summary = match self.plane.transaction_get(&caller, id) {
            Ok(summary) => summary,
            Err(error) => {
                self.show_error(&error);
                return;
            }
        };
        let token = summary
            .rollback
            .as_ref()
            .filter(|rollback| rollback.available)
            .and_then(|rollback| rollback.token.clone());
        let Some(token) = token else {
            self.overlay = Some(Overlay::TransactionDetail(summary));
            return;
        };
        match self.plane.rollback(&caller, id, &token) {
            Ok(_) => {
                if let Ok(updated) = self.plane.transaction_get(&caller, id) {
                    self.overlay = Some(Overlay::TransactionDetail(updated));
                }
                let _ = self.reload_page(true);
                self.refresh_after_apply();
            }
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn cancel_operation_from_detail(&mut self, id: &str) {
        let caller = self.caller.clone();
        match self.plane.cancel_operation(&caller, id) {
            Ok(_) => match self.plane.get_operation(&caller, id) {
                Ok(updated) => {
                    self.overlay = Some(Overlay::OperationDetail(updated));
                }
                Err(_) => self.overlay = None,
            },
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn cancel_operation(&mut self, id: &str) {
        let caller = self.caller.clone();
        match self.plane.cancel_operation(&caller, id) {
            Ok(_) => match self.open_operations() {
                Ok(()) => {}
                Err(_) => self.overlay = None,
            },
            Err(error) => {
                self.show_error(&error);
            }
        }
    }
}

struct PendingApplyPage {
    key: (String, String),
    title: String,
    session: String,
    entries: Vec<ApplyAllEntry>,
    state_changed: bool,
}

fn refresh_page_state(
    plane: &mut ControlPlane,
    caller: &Caller,
    capabilities: &ClientCapabilities,
    page: &mut PageState,
    preserve_focus: bool,
) -> Result<(), ProtocolError> {
    let result = plane.view(caller, &page.session, &page.page)?;
    install_view(plane, caller, capabilities, page, preserve_focus, result)
}

fn install_view(
    plane: &mut ControlPlane,
    caller: &Caller,
    capabilities: &ClientCapabilities,
    page: &mut PageState,
    preserve_focus: bool,
    result: ViewResult,
) -> Result<(), ProtocolError> {
    let old_focus = if preserve_focus {
        page.focusables.get(page.focus).cloned()
    } else {
        None
    };
    let old_scroll = page.scroll;
    let old_dialog_scroll = page.dialog_scroll;
    let old_dialog_open = page.dialog_open;
    let mut local_selection = BTreeMap::new();
    local_selection_overrides(&page.view.nodes, &mut local_selection);
    let mut schemas = page.schemas.clone();
    let mut view = capabilities.negotiate(&result.view)?;
    apply_local_selection_overrides(&mut view.nodes, &local_selection);
    let baseline_view = view.clone();
    apply_pending_toggles(&mut view.nodes, &page.pending_toggles);
    let mut fields = BTreeMap::new();
    let mut focusables = Vec::new();
    populate_fields(
        plane,
        caller,
        &page.session,
        &view,
        &mut schemas,
        &mut fields,
        &mut focusables,
    );
    let dialog_open = view_has_dialog(&view);
    let full_table = view_has_full_table(&view);
    if !dialog_open && !full_table {
        focusables.push(FocusItem::Discard);
    }
    let focus = old_focus
        .and_then(|item| focusables.iter().position(|candidate| *candidate == item))
        .unwrap_or(0);
    if let Some(FocusItem::Field(id)) = focusables.get(focus).cloned()
        && let Some(field) = fields.get_mut(&id)
    {
        field.control.focus();
    }
    let validation = result.validation.clone();
    let draft_revision = result.draft_revision.clone();
    let revision = result.revision.clone();
    let view_title = view.title.clone();
    page.view_result = result;
    page.view = view;
    page.baseline_view = baseline_view;
    page.validation = validation;
    page.draft_revision = draft_revision;
    page.revision = revision;
    if let Some(title) = view_title {
        page.title = title;
    }
    page.schemas = schemas;
    page.fields = fields;
    page.focusables = focusables;
    page.focus = focus;
    page.scroll = if dialog_open && !old_dialog_open {
        0
    } else {
        old_scroll
    };
    page.dialog_scroll = if dialog_open {
        if old_dialog_open {
            old_dialog_scroll
        } else {
            0
        }
    } else {
        0
    };
    page.dialog_open = dialog_open;
    page.sync_fields();
    Ok(())
}

fn flush_page_edits(
    plane: &mut ControlPlane,
    caller: &Caller,
    capabilities: &ClientCapabilities,
    page: &mut PageState,
    refresh: bool,
) -> Result<(), ProtocolError> {
    let pending: Vec<String> = page
        .fields
        .iter()
        .filter_map(|(id, field)| {
            page.synced_fields
                .get(id)
                .filter(|synced| field.control.text() != **synced)
                .map(|_| id.clone())
        })
        .collect();
    let session = page.session.clone();
    let mut updates = Vec::new();
    for id in pending {
        let Some(field) = page.fields.get_mut(&id) else {
            continue;
        };
        match field.commit_arguments() {
            Ok(Some((capability, arguments))) => updates.push((capability, arguments)),
            Ok(None) => {}
            Err(message) => {
                let label = field.label.clone();
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    format!("{} > {}: {label}: {message}", page.class_title, page.title),
                )
                .with_class(&page.class)
                .with_session(&session));
            }
        }
    }
    for toggle in &page.pending_toggles {
        updates.push((toggle.capability.clone(), toggle.arguments.clone()));
    }
    if updates.is_empty() {
        return Ok(());
    }

    // Send one configure request per capability where arguments do not conflict.
    let mut grouped: Vec<(String, serde_json::Map<String, Value>)> = Vec::new();
    for (capability, arguments) in updates {
        let object = arguments.as_object().cloned().unwrap_or_default();
        let mut merged = false;
        for (existing_capability, existing) in &mut grouped {
            if existing_capability == &capability
                && object
                    .iter()
                    .all(|(key, value)| existing.get(key).is_none_or(|old| old == value))
            {
                existing.extend(object.clone());
                merged = true;
                break;
            }
        }
        if !merged {
            grouped.push((capability, object));
        }
    }

    let mut last_validation = None;
    let mut last_draft_revision = None;
    for (capability, arguments) in grouped {
        let result = plane
            .invoke(caller, &session, &capability, &Value::Object(arguments))
            .map_err(|error| {
                ProtocolError::new(
                    error.code,
                    format!("{} > {}: {}", page.class_title, page.title, error.message),
                )
                .with_class(&page.class)
                .with_session(&session)
            })?;
        if let Some(validation) = result.validation.as_ref()
            && !validation.valid
        {
            let message = validation
                .errors
                .first()
                .map(|issue| issue.message.clone())
                .unwrap_or_else(|| "validation failed".to_owned());
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("{} > {}: {message}", page.class_title, page.title),
            )
            .with_class(&page.class)
            .with_session(&session));
        }
        last_validation = result.validation;
        last_draft_revision = result.draft_revision;
    }
    page.pending_toggles.clear();
    if refresh {
        refresh_page_state(plane, caller, capabilities, page, true)?;
    } else {
        if let Some(validation) = last_validation {
            page.validation = validation.clone();
            page.view_result.validation = validation;
        }
        if let Some(draft_revision) = last_draft_revision {
            page.draft_revision = draft_revision.clone();
            page.view_result.draft_revision = draft_revision;
        }
        page.sync_fields();
    }
    Ok(())
}

fn page_location_title(
    navigation: &Navigation,
    class: &str,
    page_id: &str,
    fallback_title: &str,
) -> String {
    if let Some(category) = navigation.categories.iter().find(|category| {
        category
            .classes
            .iter()
            .any(|class_node| class_node.id == class)
    }) && let Some(class_node) = category
        .classes
        .iter()
        .find(|class_node| class_node.id == class)
    {
        let page_title = class_node
            .pages
            .iter()
            .find(|page| page.id == page_id)
            .map(|page| page.title.as_str())
            .unwrap_or(fallback_title);
        let mut parts: Vec<String> = Vec::new();
        for title in [
            category.title.as_str(),
            class_node.title.as_str(),
            page_title,
        ] {
            let title = title.trim();
            if title.is_empty()
                || parts
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(title))
            {
                continue;
            }
            parts.push(title.to_owned());
        }
        if !parts.is_empty() {
            return parts.join(" > ");
        }
    }
    format!("{class} > {fallback_title}")
}

fn field_change_entry(page: &PageState, id: &str) -> Option<ApplyAllEntry> {
    let field = page.fields.get(id)?;
    let before = page.baseline_fields.get(id)?;
    let after = field.control.text();
    if &after == before {
        return None;
    }
    Some(ApplyAllEntry::Field {
        label: field.label.clone(),
        before: format_field_value(field.kind, before),
        after: format_field_value(field.kind, &after),
    })
}

fn format_field_value(kind: ViewNodeKind, value: &str) -> String {
    if kind == ViewNodeKind::Secret {
        return "••••••".to_owned();
    }
    if kind == ViewNodeKind::Boolean {
        return match value {
            "true" => "on".to_owned(),
            "false" => "off".to_owned(),
            other => other.to_owned(),
        };
    }
    if value.is_empty() {
        "(empty)".to_owned()
    } else {
        value.to_owned()
    }
}

fn diff_entry(diff: &raven_setup::session::PlanDiffEntry) -> ApplyAllEntry {
    let field = diff.field.as_deref().unwrap_or(diff.target.as_str());
    let label = if field.is_empty() || field == diff.target {
        format!("{} {}", diff.action, diff.target)
    } else {
        format!("{} {}", diff.action, field)
    };
    ApplyAllEntry::Diff {
        label,
        before: format_plan_value(diff.before.as_ref(), diff.sensitive),
        after: format_plan_value(diff.after.as_ref(), diff.sensitive),
    }
}

fn format_plan_value(value: Option<&Value>, sensitive: bool) -> String {
    if sensitive {
        return "••••••".to_owned();
    }
    match value {
        None | Some(Value::Null) => "(none)".to_owned(),
        Some(Value::String(text)) if text.is_empty() => "(empty)".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => {
            if *flag {
                "on".to_owned()
            } else {
                "off".to_owned()
            }
        }
        Some(Value::Number(number)) => number.to_string(),
        Some(other) => serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn seek_selectable(rows: &[NavRow], start: usize, delta: isize) -> Option<usize> {
    let count = rows.len();
    if count == 0 {
        return None;
    }
    let mut index = start.min(count - 1);
    for _ in 0..count {
        if !rows.get(index).is_some_and(|row| row.disabled) {
            return Some(index);
        }
        index = if delta < 0 {
            if index == 0 { count - 1 } else { index - 1 }
        } else if index + 1 >= count {
            0
        } else {
            index + 1
        };
    }
    None
}

fn load_navigation(plane: &mut ControlPlane, caller: &Caller) -> (Navigation, Vec<ProtocolError>) {
    let catalog = plane.catalog();
    let mut descriptors = BTreeMap::new();
    let mut errors = Vec::new();
    for module in &catalog.modules {
        if module.kind != ModuleKind::Class || !module.compatible {
            continue;
        }
        if !module.pages.is_empty() || module.disabled {
            continue;
        }
        match plane.describe(caller, &module.class) {
            Ok(descriptor) => {
                descriptors.insert(module.class.clone(), descriptor);
            }
            Err(error) => errors.push(error),
        }
    }
    (Navigation::build(&catalog, &descriptors), errors)
}

fn populate_fields(
    plane: &mut ControlPlane,
    caller: &Caller,
    session: &str,
    view: &View,
    schemas: &mut BTreeMap<String, Value>,
    fields: &mut BTreeMap<String, FormField>,
    focusables: &mut Vec<FocusItem>,
) {
    fn walk(
        plane: &mut ControlPlane,
        caller: &Caller,
        session: &str,
        nodes: &[ViewNode],
        schemas: &mut BTreeMap<String, Value>,
        fields: &mut BTreeMap<String, FormField>,
        focusables: &mut Vec<FocusItem>,
    ) {
        for node in nodes {
            if node.extensions.contains_key(TABS_EXTENSION) {
                continue;
            }
            if is_interactive_kind(node.kind) {
                let options = if let Some(binding) = OptionsBinding::from_node(node) {
                    fetch_options(plane, caller, session, &binding)
                } else if let Some(options) = node
                    .extensions
                    .get(OPTIONS_EXTENSION)
                    .and_then(Value::as_array)
                {
                    options
                        .iter()
                        .filter_map(|value| value.as_str().map(str::to_owned))
                        .collect()
                } else {
                    Vec::new()
                };
                if let Some(mut field) = FormField::from_node(node, &options) {
                    if let Some(binding) = &field.binding {
                        if !schemas.contains_key(&binding.capability)
                            && let Ok(schema) = plane.schema(caller, &binding.capability)
                        {
                            schemas.insert(binding.capability.clone(), schema.schema);
                        }
                        field.schema = schemas.get(&binding.capability).cloned();
                    }
                    fields.insert(node.id.clone(), field);
                    focusables.push(FocusItem::Field(node.id.clone()));
                }
            } else if node.kind == ViewNodeKind::Action {
                focusables.push(FocusItem::Action(node.id.clone()));
            } else if matches!(node.kind, ViewNodeKind::Table | ViewNodeKind::List)
                && SelectionBinding::from_node(node).is_some()
            {
                focusables.push(FocusItem::Selection(node.id.clone()));
            }
            walk(
                plane,
                caller,
                session,
                &node.children,
                schemas,
                fields,
                focusables,
            );
        }
    }
    let nodes = view
        .nodes
        .iter()
        .find(|node| node.kind == ViewNodeKind::Dialogs && !node.children.is_empty())
        .map(|dialog| dialog.children.as_slice())
        .unwrap_or(view.nodes.as_slice());
    walk(plane, caller, session, nodes, schemas, fields, focusables);
}

fn view_has_dialog(view: &View) -> bool {
    view.nodes
        .iter()
        .any(|node| node.kind == ViewNodeKind::Dialogs && !node.children.is_empty())
}

fn view_has_full_table(view: &View) -> bool {
    fn walk(nodes: &[ViewNode]) -> bool {
        nodes
            .iter()
            .any(|node| node.extensions.contains_key(TABLE_FILL_EXTENSION) || walk(&node.children))
    }
    walk(&view.nodes)
}

fn delete_binding(node: &ViewNode) -> Option<(String, String, serde_json::Map<String, Value>)> {
    let value = node.extensions.get(DELETE_EXTENSION)?.as_object()?;
    let capability = value.get("capability")?.as_str()?.to_owned();
    let argument = value
        .get("argument")
        .and_then(Value::as_str)
        .unwrap_or("name")
        .to_owned();
    let arguments = value
        .get("base")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Some((capability, argument, arguments))
}

fn find_tabs_node(nodes: &[ViewNode]) -> Option<&ViewNode> {
    for node in nodes {
        if node.kind == ViewNodeKind::Choice && node.extensions.contains_key(TABS_EXTENSION) {
            return Some(node);
        }
        if let Some(found) = find_tabs_node(&node.children) {
            return Some(found);
        }
    }
    None
}

fn find_dialog_action(nodes: &[ViewNode]) -> Option<String> {
    for node in nodes {
        if node.kind == ViewNodeKind::Dialogs {
            if let Some(id) = find_dialog_action(&node.children) {
                return Some(id);
            }
            continue;
        }
        if node
            .extensions
            .get(DIALOG_CANCEL_EXTENSION)
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Some(node.id.clone());
        }
        if let Some(id) = find_dialog_action(&node.children) {
            return Some(id);
        }
    }
    None
}

fn fetch_options(
    plane: &mut ControlPlane,
    caller: &Caller,
    session: &str,
    binding: &OptionsBinding,
) -> Vec<String> {
    let Ok(result) = plane.invoke(caller, session, &binding.capability, &json!({})) else {
        return Vec::new();
    };
    let Some(root) = result.result.as_ref() else {
        return Vec::new();
    };
    let mut value = root;
    if !binding.result_path.is_empty() {
        let mut current = root;
        for part in binding.result_path.split('.') {
            let Some(next) = current.get(part) else {
                return Vec::new();
            };
            current = next;
        }
        value = current;
    }
    let Value::Array(items) = value else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            Value::String(text) if !text.is_empty() => Some(text.clone()),
            Value::String(_) => None,
            other if !other.is_null() => Some(other.to_string()),
            _ => None,
        })
        .collect()
}

fn move_schema_focus(state: &mut SchemaOverlayState, delta: isize) {
    let max = state.form.fields.len();
    let count = max + 1;
    if state.focus < max {
        state.form.fields[state.focus].control.blur();
    }
    let next = (state.focus as isize + delta).rem_euclid(count as isize) as usize;
    state.focus = next;
    if next < max {
        state.form.fields[next].control.focus();
    }
}

fn schema_focused_multiline(state: &SchemaOverlayState) -> bool {
    state
        .form
        .fields
        .get(state.focus)
        .is_some_and(|field| matches!(field.control, FieldControl::Json { .. }))
}

fn schema_forward_key(state: &mut SchemaOverlayState, key: &KeyEvent) {
    if let Some(field) = state.form.fields.get_mut(state.focus) {
        field.error = None;
        field.control.handle_key(key);
    }
}

fn selection_keys(node: &ViewNode, binding: &SelectionBinding) -> Vec<String> {
    match node.kind {
        ViewNodeKind::Table => {
            let data = table_data(node);
            (0..data.rows.len())
                .filter_map(|row| row_key(&data, row, binding.key_column))
                .collect()
        }
        ViewNodeKind::List => match &node.value {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|item| match item {
                    Value::String(text) => Some(text.clone()),
                    Value::Object(map) => map
                        .get("text")
                        .or_else(|| map.get("name"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    _ => None,
                })
                .collect(),
            Some(Value::Object(map)) => map.keys().cloned().collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn set_node_selected(node: &mut ViewNode, key: &str) {
    if let Some(Value::Object(selection)) = node.extensions.get_mut(SELECTION_EXTENSION) {
        selection.insert("selected".to_owned(), json!(key));
    }
    if let Some(Value::Object(abilities)) = node.extensions.get_mut(ABILITIES_EXTENSION) {
        abilities.insert("selected".to_owned(), json!(key));
    }
}

fn local_selection_overrides(nodes: &[ViewNode], out: &mut BTreeMap<String, String>) {
    for node in nodes {
        if let Some(binding) = SelectionBinding::from_node(node)
            && let Some(selected) = binding.selected
            && !selected.is_empty()
        {
            out.insert(node.id.clone(), selected);
        }
        local_selection_overrides(&node.children, out);
    }
}

fn apply_local_selection_overrides(nodes: &mut [ViewNode], overrides: &BTreeMap<String, String>) {
    for node in nodes {
        if let Some(selected) = overrides.get(&node.id).cloned()
            && let Some(binding) = SelectionBinding::from_node(node)
            && selection_keys(node, &binding)
                .iter()
                .any(|key| key == &selected)
        {
            set_node_selected(node, &selected);
        }
        apply_local_selection_overrides(&mut node.children, overrides);
    }
}

fn absorb_view_state(baseline: &mut Value, old_state: &Value, new_state: &Value) {
    let (Some(baseline), Some(old), Some(new)) = (
        baseline.as_object_mut(),
        old_state.as_object(),
        new_state.as_object(),
    ) else {
        return;
    };
    for (key, value) in new {
        if old.get(key) != Some(value) && baseline.get(key) == old.get(key) {
            baseline.insert(key.clone(), value.clone());
        }
    }
}

fn calendar_styles(theme: DashboardTheme) -> calendar::Styles {
    calendar::Styles {
        month: Style::new().fg(theme.primary).add_modifier(Modifier::BOLD),
        focused_header: Style::new()
            .fg(theme.surface)
            .bg(theme.primary)
            .add_modifier(Modifier::BOLD),
        arrow: Style::new().fg(theme.primary),
        weekday: Style::new().fg(theme.muted),
        day: Style::new().fg(theme.fg),
        today: Style::new()
            .fg(theme.success[2])
            .add_modifier(Modifier::UNDERLINED),
        selected: Style::new()
            .fg(theme.surface)
            .bg(theme.primary)
            .add_modifier(Modifier::BOLD),
        outside_month: Style::new().fg(theme.muted),
        time_label: Style::new().fg(theme.muted),
        time_value: Style::new().fg(theme.fg),
        focused_time: Style::new()
            .fg(theme.surface)
            .bg(theme.primary)
            .add_modifier(Modifier::BOLD),
        context: Style::new().fg(theme.muted),
        hint: Style::new().fg(theme.muted),
    }
}

fn cell_text(cell: &Value) -> Option<&str> {
    match cell {
        Value::String(text) => Some(text),
        Value::Object(map) => map
            .get("text")
            .or_else(|| map.get("label"))
            .or_else(|| map.get("value"))
            .and_then(Value::as_str),
        _ => None,
    }
}

fn cell_text_owned(cell: &Value) -> String {
    match cell {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Object(map) => map
            .get("text")
            .or_else(|| map.get("label"))
            .or_else(|| map.get("value"))
            .map(|value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default(),
        other => other.to_string(),
    }
}

fn table_row_cell_checked(
    node: &ViewNode,
    key_column: usize,
    key: &str,
    column_index: usize,
) -> Option<bool> {
    let Value::Array(items) = node.value.as_ref()? else {
        return None;
    };
    for item in items {
        let Value::Array(cells) = item else {
            continue;
        };
        if cells.get(key_column).and_then(cell_text) != Some(key) {
            continue;
        }
        return match cells.get(column_index) {
            Some(Value::Object(map)) => map.get("checked").and_then(Value::as_bool),
            _ => None,
        };
    }
    None
}

fn set_table_cell_checkbox(
    node: &mut ViewNode,
    key_column: usize,
    key: &str,
    column_index: usize,
    checked: bool,
    tone: Option<&str>,
) -> bool {
    let Some(Value::Array(items)) = node.value.as_mut() else {
        return false;
    };
    for item in items {
        let Value::Array(cells) = item else {
            continue;
        };
        if cells.get(key_column).and_then(cell_text) != Some(key) {
            continue;
        }
        let Some(cell) = cells.get_mut(column_index) else {
            continue;
        };
        match cell {
            Value::Object(map) => {
                map.insert("checked".to_owned(), json!(checked));
                if let Some(tone) = tone {
                    map.insert("tone".to_owned(), json!(tone));
                } else {
                    map.remove("tone");
                }
            }
            other => {
                let text = cell_text_owned(other);
                let mut map = serde_json::Map::new();
                map.insert("text".to_owned(), json!(text));
                map.insert("checked".to_owned(), json!(checked));
                if let Some(tone) = tone {
                    map.insert("tone".to_owned(), json!(tone));
                }
                *other = Value::Object(map);
            }
        }
        return true;
    }
    false
}

fn apply_pending_toggles(nodes: &mut [ViewNode], pending: &[PendingToggle]) {
    for toggle in pending {
        if let Some(node) = find_node_mut(nodes, &toggle.node_id) {
            set_table_cell_checkbox(
                node,
                toggle.key_column,
                &toggle.row_key,
                toggle.column_index,
                toggle.checked,
                toggle.tone.as_deref(),
            );
        }
    }
}

fn find_node_mut<'a>(nodes: &'a mut [ViewNode], id: &str) -> Option<&'a mut ViewNode> {
    for node in nodes {
        if node.id == id {
            return Some(node);
        }
        if let Some(found) = find_node_mut(&mut node.children, id) {
            return Some(found);
        }
    }
    None
}

pub(crate) fn find_node<'a>(view: &'a View, id: &str) -> Option<&'a ViewNode> {
    fn walk<'a>(nodes: &'a [ViewNode], id: &str) -> Option<&'a ViewNode> {
        for node in nodes {
            if node.id == id {
                return Some(node);
            }
            if let Some(found) = walk(&node.children, id) {
                return Some(found);
            }
        }
        None
    }
    walk(&view.nodes, id)
}

pub(crate) fn is_interactive_kind(kind: ViewNodeKind) -> bool {
    matches!(
        kind,
        ViewNodeKind::Text
            | ViewNodeKind::Secret
            | ViewNodeKind::Boolean
            | ViewNodeKind::Choice
            | ViewNodeKind::Numeric
            | ViewNodeKind::Multiline
    )
}

pub(crate) fn capability_kind(
    capabilities: &[CapabilityDescriptor],
    id: &str,
) -> Option<CapabilityKind> {
    capabilities
        .iter()
        .find(|capability| capability.id == id)
        .map(|capability| capability.kind)
}

#[cfg(test)]
#[path = "app_ut.rs"]
mod tests;
