// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::{BTreeMap, BTreeSet};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use raven_setup::auth::Caller;
use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ModuleKind};
use raven_setup::control::ControlPlane;
use raven_setup::operation::OperationStatus;
use raven_setup::session::{
    InvokeResult, PlanResult, ValidationResult, View, ViewNode, ViewNodeKind, ViewResult,
};
use raven_setup::transaction::{TransactionState, TransactionSummary};
use raven_setup::wire::{ErrorCode, ProtocolError};
use serde_json::{Value, json};

use super::search::SearchState;
use crate::nav::{NavRowKind, Navigation, SearchHit};
use crate::theme::DashboardTheme;
use crate::view::{
    ClientCapabilities, FieldControl, FormField, OPTIONS_EXTENSION, OptionsBinding, SchemaForm,
};

/// Focusable UI element on a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusItem {
    Field(String),
    Action(String),
}

/// Current main screen.
pub enum Screen {
    Browser,
    Page(Box<PageState>),
}

/// Declarative page with its session, negotiated view and form state.
pub struct PageState {
    pub(crate) class: String,
    pub(crate) class_title: String,
    pub(crate) page: String,
    pub(crate) title: String,
    pub(crate) session: String,
    pub(crate) revision: String,
    pub(crate) draft_revision: String,
    pub(crate) view_result: ViewResult,
    pub(crate) view: View,
    pub(crate) validation: ValidationResult,
    pub(crate) fields: BTreeMap<String, FormField>,
    pub(crate) focusables: Vec<FocusItem>,
    pub(crate) focus: usize,
    pub(crate) scroll: usize,
    pub(crate) capabilities: Vec<CapabilityDescriptor>,
    pub(crate) schemas: BTreeMap<String, Value>,
    pub(crate) dirty: bool,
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
    Quit { selected_yes: bool },
    Result { title: String, body: String },
    Error { code: String, message: String },
}

/// Top-level TUI state.
pub struct App {
    pub(crate) plane: ControlPlane,
    pub(crate) caller: Caller,
    pub(crate) capabilities: ClientCapabilities,
    pub(crate) theme: DashboardTheme,
    pub(crate) ascii: bool,
    pub(crate) navigation: Navigation,
    pub(crate) nav_cursor: usize,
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
            ascii: false,
            navigation,
            nav_cursor: 0,
            screen: Screen::Browser,
            overlay: None,
            dirty_pages: BTreeMap::new(),
            last_catalog_error: None,
            last_event_count,
            catalog_snapshot,
        };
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
        matches!(&self.screen, Screen::Page(page) if page.dirty)
    }

    pub(crate) fn dirty_page_keys(&self) -> BTreeSet<(String, String)> {
        let mut keys: BTreeSet<(String, String)> = self.dirty_pages.keys().cloned().collect();
        if let Screen::Page(page) = &self.screen
            && page.dirty
        {
            keys.insert((page.class.clone(), page.page.clone()));
        }
        keys
    }

    fn park_or_close_page(&mut self, page: Box<PageState>) {
        if page.dirty {
            self.dirty_pages
                .insert((page.class.clone(), page.page.clone()), page);
        } else {
            let caller = self.caller.clone();
            let _ = self.plane.close_session(&caller, &page.session);
        }
    }

    fn clear_active_dirty(&mut self) {
        let key = match &mut self.screen {
            Screen::Page(page) => {
                page.dirty = false;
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

    /// Open a class page through a revision-bound session.
    pub fn open_page(&mut self, class: &str, page: &str) -> Result<(), ProtocolError> {
        if self.navigation.page(class, page).is_none() {
            let error = ProtocolError::new(
                ErrorCode::Unavailable,
                format!("page `{class}/{page}` is not available"),
            );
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
        let opened = match self.plane.open_session(&caller, class) {
            Ok(opened) => opened,
            Err(error) => {
                self.show_error(&error);
                return Err(error);
            }
        };
        let result = match self.plane.view(&caller, &opened.session, page) {
            Ok(result) => result,
            Err(error) => {
                let _ = self.plane.close_session(&caller, &opened.session);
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
        if let Some(FocusItem::Field(id)) = focusables.first()
            && let Some(field) = fields.get_mut(id)
        {
            field.control.focus();
        }
        let state = PageState {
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
            fields,
            focusables,
            focus: 0,
            scroll: 0,
            capabilities,
            schemas,
            dirty: false,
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
        let row_count = self.navigation.rows().len();
        if row_count == 0 {
            self.nav_cursor = 0;
        } else if self.nav_cursor >= row_count {
            self.nav_cursor = row_count - 1;
        }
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
        let row_count = self.navigation.rows().len();
        if row_count == 0 {
            self.nav_cursor = 0;
        } else if self.nav_cursor >= row_count {
            self.nav_cursor = row_count - 1;
        }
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
            self.overlay = Some(Overlay::Quit {
                selected_yes: false,
            });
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

    /// Periodic housekeeping (confirmed-commit deadlines, progress refresh).
    /// Returns whether a redraw is needed.
    pub fn tick(&mut self) -> bool {
        let caller = self.caller.clone();
        let mut changed = false;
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
                self.overlay = Some(Overlay::Quit {
                    selected_yes: false,
                });
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.nav_cursor = self.nav_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let len = self.navigation.rows().len();
                if self.nav_cursor + 1 < len {
                    self.nav_cursor += 1;
                }
            }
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
        if key.code == KeyCode::Esc {
            self.cancel_page();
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
            KeyCode::Char('a') if control => self.apply_current(),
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
            KeyCode::Char('a') => self.apply_current(),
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
            KeyCode::Tab => self.move_focus(1),
            KeyCode::BackTab => self.move_focus(-1),
            KeyCode::Up => self.move_focus(-1),
            KeyCode::Down => self.move_focus(1),
            KeyCode::Enter => match self.current_focus() {
                Some(FocusItem::Field(id)) => self.commit_field(&id),
                Some(FocusItem::Action(id)) => self.invoke_action(&id),
                None => {}
            },
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => {
                self.forward_focus_key(&key);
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
            Overlay::Quit { selected_yes } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => return false,
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Char('q') => {
                    keep = false;
                }
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Char('h')
                | KeyCode::Char('l') => {
                    *selected_yes = !*selected_yes;
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if *selected_yes {
                        return false;
                    }
                    keep = false;
                }
                _ => {}
            },
            Overlay::Result { .. } | Overlay::Error { .. } => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                    keep = false;
                }
            }
            Overlay::Plan(plan_overlay) => match key.code {
                KeyCode::Esc => {
                    keep = false;
                }
                KeyCode::Enter | KeyCode::Char('a') => {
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
                KeyCode::Enter => {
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

    fn activate_nav_cursor(&mut self) {
        let Some(row) = self.navigation.rows().get(self.nav_cursor).cloned() else {
            return;
        };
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
            NavRowKind::Category { category } => {
                let target = {
                    let category = &self.navigation.categories[category];
                    category.classes.first().and_then(|class| {
                        class
                            .pages
                            .first()
                            .map(|page| (class.id.clone(), page.id.clone()))
                    })
                };
                if let Some((class_id, page_id)) = target {
                    let _ = self.open_page(&class_id, &page_id);
                }
            }
            NavRowKind::Extension { .. } => {}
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

    fn forward_focus_key(&mut self, key: &KeyEvent) {
        let Some(FocusItem::Field(id)) = self.current_focus() else {
            return;
        };
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        let mut changed = false;
        if let Some(field) = page.fields.get_mut(&id) {
            let before = field.control.text();
            field.error = None;
            field.control.handle_key(key);
            changed = field.control.text() != before;
        }
        if changed {
            page.dirty = true;
        }
    }

    fn scroll_page(&mut self, delta: isize) {
        let Screen::Page(page) = &mut self.screen else {
            return;
        };
        page.scroll = page.scroll.saturating_add_signed(delta);
    }

    fn commit_field(&mut self, id: &str) {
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
        let session = match &self.screen {
            Screen::Page(page) => page.session.clone(),
            Screen::Browser => return,
        };
        let caller = self.caller.clone();
        match self
            .plane
            .invoke(&caller, &session, &capability, &arguments)
        {
            Ok(result) => self.handle_invoke_result(&capability, result, false),
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn invoke_action(&mut self, id: &str) {
        let Some((capability, arguments)) = (match &self.screen {
            Screen::Page(page) => find_node(&page.view, id).and_then(|node| {
                node.action.as_ref().map(|action| {
                    (
                        action.capability.clone(),
                        action.arguments.clone().unwrap_or_else(|| json!({})),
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

    fn handle_invoke_result(&mut self, capability: &str, result: InvokeResult, clear_dirty: bool) {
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
            let body = serde_json::to_string_pretty(result.result.as_ref().unwrap_or(&Value::Null))
                .unwrap_or_else(|_| "{}".to_owned());
            self.overlay = Some(Overlay::Result {
                title: format!("{capability} result"),
                body,
            });
            return;
        }
        let before_state = match &self.screen {
            Screen::Page(page) => Some(page.view_result.state.clone()),
            Screen::Browser => None,
        };
        match self.reload_page(true) {
            Ok(()) => {
                if clear_dirty {
                    self.clear_active_dirty();
                } else if let Screen::Page(page) = &mut self.screen
                    && before_state.as_ref() != Some(&page.view_result.state)
                {
                    page.dirty = true;
                }
            }
            Err(error) => {
                self.show_error(&error);
            }
        }
    }

    fn preview_plan(&mut self) {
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

    fn apply_current(&mut self) {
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
            Ok(plan) => self.apply_plan(plan),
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
                self.clear_active_dirty();
                let _ = self.reload_page(true);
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
        let (session, page_id, old_focus, old_scroll, old_schemas, old_dirty) = match &self.screen {
            Screen::Page(page) => (
                page.session.clone(),
                page.page.clone(),
                if preserve_focus {
                    page.focusables.get(page.focus).cloned()
                } else {
                    None
                },
                page.scroll,
                page.schemas.clone(),
                page.dirty,
            ),
            Screen::Browser => {
                return Err(ProtocolError::new(ErrorCode::Unavailable, "no active page"));
            }
        };
        let result = self.plane.view(&caller, &session, &page_id)?;
        let view = self.capabilities.negotiate(&result.view)?;
        let mut schemas = old_schemas;
        let mut fields = BTreeMap::new();
        let mut focusables = Vec::new();
        populate_fields(
            &mut self.plane,
            &caller,
            &session,
            &view,
            &mut schemas,
            &mut fields,
            &mut focusables,
        );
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
        let Screen::Page(page) = &mut self.screen else {
            return Err(ProtocolError::new(ErrorCode::Unavailable, "no active page"));
        };
        page.view_result = result;
        page.view = view;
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
        page.scroll = old_scroll;
        page.dirty = old_dirty;
        Ok(())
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

fn load_navigation(plane: &mut ControlPlane, caller: &Caller) -> (Navigation, Vec<ProtocolError>) {
    let catalog = plane.catalog();
    let mut descriptors = BTreeMap::new();
    let mut errors = Vec::new();
    for module in &catalog.modules {
        if module.kind != ModuleKind::Class || !module.compatible {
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
    walk(
        plane,
        caller,
        session,
        &view.nodes,
        schemas,
        fields,
        focusables,
    );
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
