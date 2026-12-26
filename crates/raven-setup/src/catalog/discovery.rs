// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Manifest-only catalog and module/extension summaries.

use serde::{Deserialize, Serialize};

use crate::sdk::manifest::{ManifestCapability, ManifestPage};
use crate::wire::ProtocolRange;

/// Whether an installed module owns a class or extends another class/category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleKind {
    /// Module owning one configuration class.
    Class,
    /// Module contributing namespaced resources under a target class or category.
    Extension,
}

/// Module lifecycle state reported by discovery and health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleState {
    /// Manifest discovered; module process not started.
    Discovered,
    /// Module process is starting and negotiating its handshake.
    Activating,
    /// Module is active and usable.
    Active,
    /// Module is active with reduced capability or a health warning.
    Degraded,
    /// Manifest or protocol is incompatible with this control plane.
    Incompatible,
    /// Module failed to activate or crashed.
    Failed,
    /// Module is stopping and draining sessions or transactions.
    Stopping,
    /// Module process is stopped.
    Stopped,
}

/// Presentation/navigation metadata for a module or class.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Navigation {
    /// Category title shown by navigation frontends.
    pub category_title: String,
    /// Numeric ordering hint within the category.
    pub order: i32,
}

/// Manifest-only module summary returned by `catalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleSummary {
    /// Globally unique module id.
    pub id: String,
    /// Module kind.
    pub kind: ModuleKind,
    /// Owned class id.
    pub class: String,
    /// Display title.
    pub title: String,
    /// Navigation category id.
    pub category: String,
    /// Navigation metadata.
    pub navigation: Navigation,
    /// Module package version.
    pub version: String,
    /// Installed and visible in navigation, but not activatable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    /// Supported protocol range.
    pub protocol: ProtocolRange,
    /// Current lifecycle state.
    pub state: ModuleState,
    /// Whether manifest and protocol are compatible with this control plane.
    pub compatible: bool,
    /// IDs of extensions attached to this module's class.
    pub extensions: Vec<String>,
    /// Static page metadata from the module manifest (manifest-only navigation).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<ManifestPage>,
    /// Static capability metadata from the module manifest (manifest-only search).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capability_meta: Vec<ManifestCapability>,
}

/// Manifest-only extension summary returned by `catalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionSummary {
    /// Globally unique namespaced extension id.
    pub id: String,
    /// Target class attachment, when the extension attaches to a class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_class: Option<String>,
    /// Target category attachment, when the extension attaches to a category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_category: Option<String>,
    /// Navigation category id.
    pub category: String,
    /// Class owned by the extension, when it owns state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_class: Option<String>,
    /// Current lifecycle state.
    pub state: ModuleState,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Manifest-only discovery result returned by `catalog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    /// Installed class modules.
    pub modules: Vec<ModuleSummary>,
    /// Installed extensions.
    pub extensions: Vec<ExtensionSummary>,
}

#[cfg(test)]
#[path = "discovery_ut.rs"]
mod tests;
