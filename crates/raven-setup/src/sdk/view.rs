// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Declarative view construction and validation helpers.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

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
    if node.kind == ViewNodeKind::Action && node.action.is_none() {
        return Err(usage(format!(
            "action node `{}` requires an action binding",
            node.id
        )));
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
