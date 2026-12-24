// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Capability schema request/result and action metadata.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::descriptor::{CapabilityKind, ConfirmedCommitDescriptor};
use crate::transaction::TransactionSemantics;

/// Action metadata returned by `schema`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapabilityAction {
    /// Query, mutation or operation.
    pub kind: CapabilityKind,
    /// Short human-readable summary.
    pub summary: String,
    /// Mutation semantics, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantics: Option<TransactionSemantics>,
    /// Confirmed-commit metadata, when supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_commit: Option<ConfirmedCommitDescriptor>,
}

/// Parameters of `schema`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaParams {
    /// Capability id whose schema is requested.
    pub capability: String,
}

/// Result of `schema`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SchemaResult {
    /// Capability id.
    pub capability: String,
    /// Exact JSON Schema of the capability arguments.
    pub schema: Value,
    /// Optional action metadata for frontends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<CapabilityAction>,
}

#[cfg(test)]
#[path = "schema_ut.rs"]
mod tests;
