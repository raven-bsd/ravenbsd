// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Declarative view construction and validation helpers.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::session::{ActionBinding, View, ViewNode, ViewNodeKind};
use crate::wire::{ErrorCode, ProtocolError};

use super::is_valid_name;

const MAX_DEPTH: usize = 64;

/// Additive view-node extension declaring a field-to-capability argument binding.
///
/// Shape: `{"capability": "<id>", "argument": "<name>", "base": { ... }}`.
pub const BINDING_EXTENSION: &str = "x-setup-binding";
/// Additive view-node extension declaring a choice option query source.
///
/// Shape: `{"capability": "<id>", "result_path": "<dotted path>"}`.
pub const OPTIONS_EXTENSION: &str = "x-setup-options";
/// Semantic tone for a view node or table cell (`success`, `warning`, `error`, `muted`, `accent`).
pub const TONE_EXTENSION: &str = "x-setup-tone";
/// Selectable table/list metadata: capability binding, key column, selected key and info query.
pub const SELECTION_EXTENSION: &str = "x-setup-selection";
/// Mark an action node as immediately executable through plan/apply.
pub const IMMEDIATE_ACTION_EXTENSION: &str = "x-setup-immediate";
/// Presentation format for an action/query result (`markdown`).
pub const RESULT_FORMAT_EXTENSION: &str = "x-setup-result-format";
/// Optional spacing override for a view node (`compact` or `normal`).
pub const SPACING_EXTENSION: &str = "x-setup-spacing";
/// Mark a bound field as view/session state: commit immediately, reload and do not mark dirty.
pub const EPHEMERAL_EXTENSION: &str = "x-setup-ephemeral";
/// Optional picker metadata for bound fields (`x-setup-picker`).
///
/// Shape: `{"kind": "datetime", "date_field": "<node-id>", "time_field": "<node-id>",
/// "context_field": "<optional node-id>", "today": "YYYY-MM-DD"}`. Frontends may open a
/// local date/time picker and update the named field controls without invoking the module.
pub const PICKER_EXTENSION: &str = "x-setup-picker";
/// Versioned interactive-table ability metadata reconstructable by any GUI/TUI.
///
/// Shape: `{"version": 1, "kind": "checkbox-table", "row_key": {"column": 0, "argument": "name"},
/// "selected": "...", "columns": [{"id", "label", "kind": "text"|"checkbox", "focusable",
/// "on_tone", "off_tone", "toggle": {"capability", "arguments"}}], "keys": {...},
/// "inspect": {"capability", "argument", "format"}, "apply": {"label"}, "discard": {"label"}}`.
/// Toggle arguments may use `@row.key` and `@toggled` placeholders.
pub const ABILITIES_EXTENSION: &str = "x-setup-abilities";
/// Mark an action node as the generic page Apply button (plan + apply current draft).
pub const APPLY_ACTION_EXTENSION: &str = "x-setup-apply";
/// Render a Choice node as a classic tab strip; its options are the tab labels.
pub const TABS_EXTENSION: &str = "x-setup-tabs";
/// Render a Choice node as a collapsed dropdown instead of a radio group.
///
/// Shape: `true`. The node must carry options through `x-setup-options` (an array or an
/// options binding). Frontends that do not advertise [`DROPDOWN_FEATURE`] use the node's
/// declared `fallback`.
pub const DROPDOWN_EXTENSION: &str = "x-setup-dropdown";
/// Presentation feature required by dropdown Choice nodes.
pub const DROPDOWN_FEATURE: &str = "view.choice.dropdown";
/// Render an integer Numeric node as a bounded slider.
pub const SLIDER_EXTENSION: &str = "x-setup-slider";
/// A form containing a row of vertical sliders with a shared signed scale.
/// Optional `unit`, `height`, and `bottom_margin` configure its layout.
pub const VERTICAL_SLIDERS_EXTENSION: &str = "x-setup-vertical-sliders";
/// Presentation feature required by slider nodes.
pub const SLIDER_FEATURE: &str = "view.numeric.slider";
/// Request a temporary preview for this bound field or action, never a draft mutation.
pub const PREVIEW_EXTENSION: &str = "x-setup-preview";
/// Temporary inline action caption. Refresh while present, without replacing draft fields.
pub const BUSY_CAPTION_EXTENSION: &str = "x-setup-busy-caption";
/// Frontend supports reversible live previews on bound controls.
pub const PREVIEW_FEATURE: &str = "view.preview";

/// Portable numeric slider metadata, shared by modules and frontends.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Slider {
    /// Inclusive lower bound.
    pub min: i32,
    /// Inclusive upper bound.
    pub max: i32,
    /// Positive keyboard increment.
    pub step: i32,
    /// Readout unit, excluded from the numeric binding.
    #[serde(default)]
    pub suffix: String,
}

impl Slider {
    /// Decode and check both the presentation and its initial numeric value.
    pub fn from_node(node: &ViewNode) -> Result<(Self, i32), ProtocolError> {
        let invalid = || usage(format!("invalid slider on `{}`", node.id));
        let settings: Self = serde_json::from_value(
            node.extensions
                .get(SLIDER_EXTENSION)
                .ok_or_else(invalid)?
                .clone(),
        )
        .map_err(|_| invalid())?;
        let value = node
            .value
            .as_ref()
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(invalid)?;
        if node.kind != ViewNodeKind::Numeric
            || !node.required.iter().flatten().any(|f| f == SLIDER_FEATURE)
            || !(settings.min..=settings.max).contains(&value)
            || settings.step <= 0
            || settings.suffix.chars().any(char::is_control)
        {
            return Err(invalid());
        }
        Ok((settings, value))
    }
}
/// Render a Choice node as a vertical selectable list instead of a radio group.
///
/// Shape: `true`. The node must carry options through `x-setup-options` (an array or an
/// options binding). Frontends that do not advertise [`CHOICE_LIST_FEATURE`] use the node's
/// declared `fallback`.
pub const CHOICE_LIST_EXTENSION: &str = "x-setup-choice-list";
/// Presentation feature required by list Choice nodes.
pub const CHOICE_LIST_FEATURE: &str = "view.choice.list";
/// A mutation button edits the current draft and preserves its Discard baseline.
pub const DRAFT_ACTION_EXTENSION: &str = "x-setup-draft-action";
/// A previewable control supplies a current numeric or boolean reading.
pub const LIVE_READING_EXTENSION: &str = "x-setup-live-reading";
/// Rebuild the form when this choice list's available options change.
pub const LIVE_OPTIONS_EXTENSION: &str = "x-setup-live-options";
/// Expand a table node to fill the remaining page height.
pub const TABLE_FILL_EXTENSION: &str = "x-setup-table-fill";
/// Mark a dialog action as the modal cancel action (discard edits without flushing).
pub const DIALOG_CANCEL_EXTENSION: &str = "x-setup-dialog-cancel";
/// Render an action node as a standard inline button in page flow.
pub const INLINE_ACTION_EXTENSION: &str = "x-setup-inline-action";
/// Marks a selectable table with a delete-request capability invoked by Delete.
pub const DELETE_EXTENSION: &str = "x-setup-delete";

/// Build a view incrementally while rejecting duplicate node ids.
#[derive(Clone, Debug)]
pub struct ViewBuilder {
    view: View,
}

impl ViewBuilder {
    /// Start an empty view with an optional title.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            view: View {
                title: Some(title.into()),
                nodes: Vec::new(),
            },
        }
    }

    /// Add a top-level semantic node.
    pub fn push(mut self, node: ViewNode) -> Result<Self, ProtocolError> {
        self.view.nodes.push(node);
        validate_view(&self.view)?;
        Ok(self)
    }

    /// Finish the view.
    pub fn build(self) -> View {
        self.view
    }
}

/// Construct a generic node with a valid stable id.
pub fn view_node(id: impl Into<String>, kind: ViewNodeKind) -> Result<ViewNode, ProtocolError> {
    let id = id.into();
    if !is_valid_name(&id) {
        return Err(usage(format!(
            "view node id must be a valid identifier, got `{id}`"
        )));
    }
    Ok(ViewNode {
        id,
        kind,
        label: None,
        title: None,
        help: None,
        value: None,
        children: Vec::new(),
        action: None,
        fallback: None,
        required: None,
        accessibility: None,
        extensions: BTreeMap::new(),
    })
}

/// Construct a section node with child nodes.
pub fn section_node(
    id: impl Into<String>,
    title: impl Into<String>,
    children: Vec<ViewNode>,
) -> Result<ViewNode, ProtocolError> {
    let title = title.into();
    if title.trim().is_empty() {
        return Err(usage("section title must not be empty"));
    }
    let mut node = view_node(id, ViewNodeKind::Section)?;
    node.title = Some(title);
    node.children = children;
    let mut ids = BTreeSet::new();
    validate_node(&node, &mut ids, 0)?;
    Ok(node)
}

/// Construct a text field/display node.
pub fn text_node(
    id: impl Into<String>,
    label: impl Into<String>,
    value: Value,
) -> Result<ViewNode, ProtocolError> {
    let label = label.into();
    if label.trim().is_empty() {
        return Err(usage("text node label must not be empty"));
    }
    let mut node = view_node(id, ViewNodeKind::Text)?;
    node.label = Some(label);
    node.value = Some(value);
    Ok(node)
}

/// Construct an action node bound to a capability.
pub fn action_node(
    id: impl Into<String>,
    label: impl Into<String>,
    capability: impl Into<String>,
    arguments: Option<Value>,
) -> Result<ViewNode, ProtocolError> {
    let label = label.into();
    let capability = capability.into();
    if label.trim().is_empty() {
        return Err(usage("action node label must not be empty"));
    }
    if !is_valid_name(&capability) {
        return Err(usage(format!(
            "action capability must be a valid identifier, got `{capability}`"
        )));
    }
    let mut node = view_node(id, ViewNodeKind::Action)?;
    node.label = Some(label);
    node.action = Some(ActionBinding {
        capability,
        arguments,
    });
    Ok(node)
}

/// Construct the generic page Apply button (plan and apply the current draft).
pub fn apply_node(
    id: impl Into<String>,
    label: impl Into<String>,
) -> Result<ViewNode, ProtocolError> {
    let label = label.into();
    if label.trim().is_empty() {
        return Err(usage("apply node label must not be empty"));
    }
    let mut node = view_node(id, ViewNodeKind::Action)?;
    node.label = Some(label);
    node.extensions
        .insert(APPLY_ACTION_EXTENSION.to_owned(), json!(true));
    Ok(node)
}

/// Validate the versioned `x-setup-abilities` extension.
pub fn validate_abilities(value: &Value) -> Result<(), ProtocolError> {
    let object = value
        .as_object()
        .ok_or_else(|| usage("abilities extension must be an object"))?;
    if object.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(usage("abilities extension version must be 1"));
    }
    let kind = object.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind != "checkbox-table" {
        return Err(usage(format!("unsupported abilities kind `{kind}`")));
    }
    let row_key = object
        .get("row_key")
        .and_then(Value::as_object)
        .ok_or_else(|| usage("abilities row_key must be an object"))?;
    if row_key
        .get("argument")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(usage("abilities row_key argument is required"));
    }
    let columns = object
        .get("columns")
        .and_then(Value::as_array)
        .ok_or_else(|| usage("abilities columns must be an array"))?;
    if columns.is_empty() {
        return Err(usage("abilities columns must not be empty"));
    }
    let mut ids = BTreeSet::new();
    for column in columns {
        let column = column
            .as_object()
            .ok_or_else(|| usage("abilities column must be an object"))?;
        let id = column.get("id").and_then(Value::as_str).unwrap_or("");
        if !is_valid_name(id) || !ids.insert(id.to_owned()) {
            return Err(usage(format!(
                "invalid or duplicate abilities column `{id}`"
            )));
        }
        let kind = column.get("kind").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, "text" | "checkbox") {
            return Err(usage(format!("unknown abilities column kind `{kind}`")));
        }
        if kind == "checkbox" {
            let toggle = column
                .get("toggle")
                .and_then(Value::as_object)
                .ok_or_else(|| usage(format!("checkbox column `{id}` needs a toggle binding")))?;
            let capability = toggle
                .get("capability")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !is_valid_name(capability) {
                return Err(usage(format!(
                    "checkbox column `{id}` toggle capability is invalid"
                )));
            }
            if !toggle.get("arguments").is_some_and(Value::is_object) {
                return Err(usage(format!(
                    "checkbox column `{id}` toggle arguments must be an object"
                )));
            }
        }
    }
    if let Some(inspect) = object.get("inspect") {
        let inspect = inspect
            .as_object()
            .ok_or_else(|| usage("abilities inspect must be an object"))?;
        let capability = inspect
            .get("capability")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !is_valid_name(capability) {
            return Err(usage("abilities inspect capability is invalid"));
        }
    }
    Ok(())
}

/// Validate stable ids, action bindings, required features and fallback trees.
pub fn validate_view(view: &View) -> Result<(), ProtocolError> {
    let mut ids = BTreeSet::new();
    for node in &view.nodes {
        validate_node(node, &mut ids, 0)?;
    }
    Ok(())
}

fn validate_node(
    node: &ViewNode,
    ids: &mut BTreeSet<String>,
    depth: usize,
) -> Result<(), ProtocolError> {
    if depth > MAX_DEPTH {
        return Err(usage("view nesting exceeds limit"));
    }
    if !is_valid_name(&node.id) {
        return Err(usage(format!(
            "view node id must be a valid identifier, got `{}`",
            node.id
        )));
    }
    if !ids.insert(node.id.clone()) {
        return Err(conflict(format!(
            "view contains duplicate node id `{}`",
            node.id
        )));
    }
    let is_apply = node
        .extensions
        .get(APPLY_ACTION_EXTENSION)
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if node.kind == ViewNodeKind::Action && node.action.is_none() && !is_apply {
        return Err(usage(format!(
            "action node `{}` requires an action binding",
            node.id
        )));
    }
    if let Some(abilities) = node.extensions.get(ABILITIES_EXTENSION) {
        validate_abilities(abilities)?;
    }
    if node.extensions.contains_key(SLIDER_EXTENSION) {
        Slider::from_node(node)?;
    }
    if let Some(flag) = node.extensions.get(PREVIEW_EXTENSION)
        && (flag.as_bool() != Some(true)
            || !node.required.iter().flatten().any(|f| f == PREVIEW_FEATURE)
            || !(node.action.is_some() || node.extensions.contains_key(BINDING_EXTENSION)))
    {
        return Err(usage(format!("invalid preview binding on `{}`", node.id)));
    }
    for (extension, label) in [
        (DROPDOWN_EXTENSION, "dropdown"),
        (CHOICE_LIST_EXTENSION, "list"),
    ] {
        if let Some(value) = node.extensions.get(extension) {
            if node.kind != ViewNodeKind::Choice {
                return Err(usage(format!(
                    "view node `{}` can only use `{extension}` on a choice",
                    node.id
                )));
            }
            if value.as_bool() != Some(true) {
                return Err(usage(format!(
                    "view node `{}` {label} extension must be true",
                    node.id
                )));
            }
            match node.extensions.get(OPTIONS_EXTENSION) {
                Some(Value::Array(items)) if !items.is_empty() => {
                    if items
                        .iter()
                        .any(|item| item.as_str().is_none_or(str::is_empty))
                    {
                        return Err(usage(format!(
                            "view node `{}` {label} options must be non-empty strings",
                            node.id
                        )));
                    }
                }
                Some(Value::Object(binding))
                    if binding
                        .get("capability")
                        .and_then(Value::as_str)
                        .is_some_and(|capability| !capability.is_empty()) => {}
                _ => {
                    return Err(usage(format!(
                        "view node `{}` {label} requires options",
                        node.id
                    )));
                }
            }
        }
    }
    if let Some(action) = &node.action
        && !is_valid_name(&action.capability)
    {
        return Err(usage(format!(
            "action node `{}` capability is invalid",
            node.id
        )));
    }
    if let Some(required) = &node.required
        && required.iter().any(|feature| feature.trim().is_empty())
    {
        return Err(usage(format!(
            "view node `{}` contains an empty required feature",
            node.id
        )));
    }
    if let Some(fallback) = &node.fallback {
        validate_node(fallback, ids, depth + 1)?;
    }
    for child in &node.children {
        validate_node(child, ids, depth + 1)?;
    }
    Ok(())
}

fn usage(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Usage, message)
}

fn conflict(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Conflict, message)
}

#[cfg(test)]
#[path = "view_ut.rs"]
mod tests;
