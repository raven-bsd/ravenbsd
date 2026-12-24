// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Declarative semantic views and the view method messages.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::validation::ValidationResult;

/// Declarative semantic node kind. The vocabulary is additive in minor versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewNodeKind {
    /// Grouping section.
    Section,
    /// Form container.
    Form,
    /// Single-line text field.
    Text,
    /// Write-only secret field.
    Secret,
    /// Boolean field.
    Boolean,
    /// Choice or enum field.
    Choice,
    /// Numeric field.
    Numeric,
    /// Multi-line text field.
    Multiline,
    /// List container.
    List,
    /// Table container.
    Table,
    /// Hierarchical navigation tree.
    HierarchicalNavigation,
    /// Conditional branch (`if`/then/else).
    Conditional,
    /// Read-only value display.
    ReadOnly,
    /// Help text.
    Help,
    /// Validation feedback.
    Validation,
    /// Confirmation prompt.
    Confirmation,
    /// Progress display.
    Progress,
    /// Dialog node.
    Dialogs,
    /// Wizard or page-stack node.
    Wizard,
    /// Summary node.
    Summary,
    /// Action bar container.
    ActionBar,
    /// Action referencing a capability and argument binding.
    Action,
}

/// Accessibility metadata attached to a semantic view node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessibilityMetadata {
    /// Accessible label/name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Accessible description/help.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Semantic role hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Reference from a view action to a typed capability invocation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionBinding {
    /// Capability id to invoke.
    pub capability: String,
    /// Argument binding supplied by the frontend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
}

/// One declarative semantic view node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewNode {
    /// Stable node id.
    pub id: String,
    /// Semantic node kind.
    pub kind: ViewNodeKind,
    /// Optional display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional node title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional help text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// Optional current value or leaf content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    /// Child nodes for containers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ViewNode>,
    /// Capability action binding for action nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ActionBinding>,
    /// Safe fallback node when an optional feature is unsupported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Box<ViewNode>>,
    /// Required presentation features for this node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
    /// Optional accessibility metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessibility: Option<AccessibilityMetadata>,
    /// Additive minor-version fields preserved by round trips.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, Value>,
}

/// A declarative page view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct View {
    /// Optional view title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Top-level semantic nodes.
    #[serde(default)]
    pub nodes: Vec<ViewNode>,
}

/// Parameters of `view`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewParams {
    /// Session id.
    pub session: String,
    /// Page id.
    pub page: String,
}

/// Result of `view`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewResult {
    /// Class id.
    pub class: String,
    /// Page id.
    pub page: String,
    /// Opaque authoritative class revision.
    pub revision: String,
    /// Opaque draft revision.
    pub draft_revision: String,
    /// Combined state for the page.
    pub state: Value,
    /// Declarative view.
    pub view: View,
    /// Validation summary.
    pub validation: ValidationResult,
}

#[cfg(test)]
#[path = "view_ut.rs"]
mod tests;
