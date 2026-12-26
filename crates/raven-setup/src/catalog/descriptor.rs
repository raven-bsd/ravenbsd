// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Class descriptors, capabilities and describe parameters.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::discovery::Navigation;
use crate::session::StateCategory;
use crate::transaction::TransactionSemantics;

/// Parameters of `describe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescribeParams {
    /// Class id to describe.
    pub class: String,
}

/// State support declaration of a class.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigurationDescriptor {
    /// State categories supported by the class.
    pub state_model: Vec<StateCategory>,
    /// Whether any capability can guarantee confirmed commit.
    pub supports_confirmed_commit: bool,
}

/// A semantic page in a class descriptor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageDescriptor {
    /// Stable page id within the class.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Ordering hint within the class.
    pub order: i32,
}

/// Confirmed-commit metadata advertised by a capability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmedCommitDescriptor {
    /// Whether the capability claims a verified durable rollback path.
    pub supported: bool,
    /// Minimum accepted confirmation deadline in seconds.
    pub min_seconds: u64,
    /// Maximum accepted confirmation deadline in seconds.
    pub max_seconds: u64,
}

/// Capability kind in a class descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    /// Side-effect-free immediate query.
    Query,
    /// Candidate-draft mutation applied through plan/apply.
    Mutation,
    /// Long-running side-effect-free operation started by `invoke`.
    Operation,
}

/// One typed capability of a class descriptor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapabilityDescriptor {
    /// Stable capability id, namespaced for extensions.
    pub id: String,
    /// Query, mutation or operation.
    pub kind: CapabilityKind,
    /// Short human-readable summary.
    pub summary: String,
    /// JSON Schema of the capability arguments.
    pub schema: Value,
    /// Mutation semantics, when the capability is a mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantics: Option<TransactionSemantics>,
    /// Confirmed-commit metadata, when supported by the capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_commit: Option<ConfirmedCommitDescriptor>,
}

/// One module-declared CLI verb mapped onto an existing capability.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CliCommandDescriptor {
    /// CLI verb name (for example `status` or `restart`).
    pub name: String,
    /// Capability invoked by this verb.
    pub capability: String,
    /// Schema property names filled from positional CLI arguments, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub positional: Vec<String>,
    /// Fixed argument values merged into every invocation of this verb.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub defaults: BTreeMap<String, Value>,
    /// Optional human summary overriding the capability summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl CliCommandDescriptor {
    /// Start a CLI verb bound to one capability.
    pub fn new(name: impl Into<String>, capability: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            capability: capability.into(),
            positional: Vec::new(),
            defaults: BTreeMap::new(),
            summary: None,
        }
    }

    /// Map positional CLI arguments to capability schema properties in order.
    pub fn positional(mut self, fields: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.positional = fields.into_iter().map(Into::into).collect();
        self
    }

    /// Merge one fixed value into the capability arguments for this verb.
    pub fn default_value(mut self, field: impl Into<String>, value: Value) -> Self {
        self.defaults.insert(field.into(), value);
        self
    }

    /// Override the verb's help summary.
    pub fn with_summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = Some(summary.into());
        self
    }
}

/// Full descriptor of one class, returned after lazy module activation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClassDescriptor {
    /// Class id.
    pub id: String,
    /// Navigation category id.
    pub category: String,
    /// Navigation metadata.
    pub navigation: Navigation,
    /// Display title.
    pub title: String,
    /// Owning module id.
    pub module: String,
    /// Module package version.
    pub version: String,
    /// State-model declaration.
    pub configuration: ConfigurationDescriptor,
    /// Pages exposed by this class.
    pub pages: Vec<PageDescriptor>,
    /// Capabilities exposed by this class.
    pub capabilities: Vec<CapabilityDescriptor>,
    /// Optional module-provided deterministic CLI verbs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cli_commands: Vec<CliCommandDescriptor>,
}

#[cfg(test)]
#[path = "descriptor_ut.rs"]
mod tests;
