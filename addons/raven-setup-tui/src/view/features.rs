// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeSet;

use raven_setup::sdk::view::{CHOICE_LIST_FEATURE, DROPDOWN_FEATURE};
use raven_setup::session::{View, ViewNode, ViewNodeKind};
use raven_setup::wire::{ErrorCode, ProtocolError};
use serde_json::json;

/// Presentation features advertised by a frontend (`hello.client_features`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientCapabilities {
    features: BTreeSet<String>,
}

impl ClientCapabilities {
    /// Build a capability set from feature names.
    pub fn new(features: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            features: features.into_iter().map(Into::into).collect(),
        }
    }

    /// Every presentation feature the TUI implements.
    pub fn tui() -> Self {
        let mut caps = Self::new([
            "action.query",
            "action.mutation",
            "action.operation",
            "action.confirmed_commit",
            "progress",
            "async_operations",
            "accessibility",
            "conditional",
            "secrets",
            "dialogs",
            "wizard",
            "validation",
            "confirmation",
            "table",
        ]);
        for kind in ALL_KINDS {
            caps.features.insert(view_kind_feature(kind).to_owned());
        }
        caps.features.insert(DROPDOWN_FEATURE.to_owned());
        caps.features
            .insert(raven_setup::sdk::view::SLIDER_FEATURE.to_owned());
        caps.features
            .insert(raven_setup::sdk::view::PREVIEW_FEATURE.to_owned());
        caps.features.insert(CHOICE_LIST_FEATURE.to_owned());
        caps
    }

    /// Remove a feature (tests and older-frontend simulation).
    pub fn without(mut self, feature: impl Into<String>) -> Self {
        self.features.remove(&feature.into());
        self
    }

    /// Whether one feature is advertised.
    pub fn supports(&self, feature: &str) -> bool {
        self.features.contains(feature)
    }

    /// Advertised features in deterministic order.
    pub fn features(&self) -> impl Iterator<Item = &str> {
        self.features.iter().map(String::as_str)
    }

    /// Negotiate a view, applying declared fallbacks or failing closed with
    /// `EUNSUPPORTEDVIEW`.
    pub fn negotiate(&self, view: &View) -> Result<View, ProtocolError> {
        let mut out = view.clone();
        let mut nodes = Vec::with_capacity(view.nodes.len());
        for node in &view.nodes {
            nodes.push(negotiate_node(self, node)?);
        }
        out.nodes = nodes;
        Ok(out)
    }
}

const ALL_KINDS: [ViewNodeKind; 22] = [
    ViewNodeKind::Section,
    ViewNodeKind::Form,
    ViewNodeKind::Text,
    ViewNodeKind::Secret,
    ViewNodeKind::Boolean,
    ViewNodeKind::Choice,
    ViewNodeKind::Numeric,
    ViewNodeKind::Multiline,
    ViewNodeKind::List,
    ViewNodeKind::Table,
    ViewNodeKind::HierarchicalNavigation,
    ViewNodeKind::Conditional,
    ViewNodeKind::ReadOnly,
    ViewNodeKind::Help,
    ViewNodeKind::Validation,
    ViewNodeKind::Confirmation,
    ViewNodeKind::Progress,
    ViewNodeKind::Dialogs,
    ViewNodeKind::Wizard,
    ViewNodeKind::Summary,
    ViewNodeKind::ActionBar,
    ViewNodeKind::Action,
];

/// The `client_features` token for a semantic view node kind.
pub fn view_kind_feature(kind: ViewNodeKind) -> &'static str {
    match kind {
        ViewNodeKind::Section => "view.section",
        ViewNodeKind::Form => "view.form",
        ViewNodeKind::Text => "view.text",
        ViewNodeKind::Secret => "view.secret",
        ViewNodeKind::Boolean => "view.boolean",
        ViewNodeKind::Choice => "view.choice",
        ViewNodeKind::Numeric => "view.numeric",
        ViewNodeKind::Multiline => "view.multiline",
        ViewNodeKind::List => "view.list",
        ViewNodeKind::Table => "view.table",
        ViewNodeKind::HierarchicalNavigation => "view.hierarchical_navigation",
        ViewNodeKind::Conditional => "view.conditional",
        ViewNodeKind::ReadOnly => "view.read_only",
        ViewNodeKind::Help => "view.help",
        ViewNodeKind::Validation => "view.validation",
        ViewNodeKind::Confirmation => "view.confirmation",
        ViewNodeKind::Progress => "view.progress",
        ViewNodeKind::Dialogs => "view.dialogs",
        ViewNodeKind::Wizard => "view.wizard",
        ViewNodeKind::Summary => "view.summary",
        ViewNodeKind::ActionBar => "view.action_bar",
        ViewNodeKind::Action => "view.action",
    }
}

fn is_safety_critical(kind: ViewNodeKind) -> bool {
    matches!(
        kind,
        ViewNodeKind::Secret
            | ViewNodeKind::Validation
            | ViewNodeKind::Confirmation
            | ViewNodeKind::Action
            | ViewNodeKind::ActionBar
    )
}

fn is_safety_feature(feature: &str) -> bool {
    matches!(
        feature,
        "view.secret"
            | "secrets"
            | "view.validation"
            | "validation"
            | "view.confirmation"
            | "confirmation"
            | "view.action"
            | "action.query"
            | "action.mutation"
            | "action.operation"
            | "action.confirmed_commit"
    )
}

pub(crate) fn negotiate_node(
    caps: &ClientCapabilities,
    node: &ViewNode,
) -> Result<ViewNode, ProtocolError> {
    let mut missing = BTreeSet::new();
    let kind_feature = view_kind_feature(node.kind);
    if !caps.supports(kind_feature) {
        missing.insert(kind_feature.to_owned());
    }
    if let Some(required) = &node.required {
        for feature in required {
            if !caps.supports(feature) {
                missing.insert(feature.clone());
            }
        }
    }
    if !missing.is_empty() {
        let unsafe_to_downgrade = is_safety_critical(node.kind)
            || missing.iter().any(|feature| is_safety_feature(feature));
        if !unsafe_to_downgrade && let Some(fallback) = &node.fallback {
            return negotiate_node(caps, fallback);
        }
        let missing_features: Vec<&str> = missing.iter().map(String::as_str).collect();
        return Err(ProtocolError::new(
            ErrorCode::UnsupportedView,
            format!(
                "view node `{}` requires unsupported features: {}",
                node.id,
                missing_features.join(", ")
            ),
        )
        .with_details(json!({
            "node": node.id,
            "missing_features": missing_features,
        })));
    }
    let mut out = node.clone();
    let mut children = Vec::with_capacity(node.children.len());
    for child in &node.children {
        children.push(negotiate_node(caps, child)?);
    }
    out.children = children;
    Ok(out)
}

#[cfg(test)]
#[path = "features_ut.rs"]
mod tests;
