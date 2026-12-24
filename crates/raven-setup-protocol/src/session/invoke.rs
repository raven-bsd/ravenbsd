// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Typed capability invocation parameters and result.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::validation::ValidationResult;
use super::view::View;

/// Parameters of `invoke`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InvokeParams {
    /// Session id.
    pub session: String,
    /// Capability id.
    pub capability: String,
    /// Arguments validated against the capability JSON Schema.
    #[serde(default)]
    pub arguments: Value,
}

/// Result shape for `invoke`; exactly one category of fields is populated by the module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InvokeResult {
    /// Query result, for query capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Updated draft revision, for mutation capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<String>,
    /// Optional validation summary after a mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<ValidationResult>,
    /// Optional updated view after a mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
    /// Operation id, for operation capabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

impl InvokeResult {
    /// Construct a query result.
    pub fn query(result: Value) -> Self {
        Self {
            result: Some(result),
            draft_revision: None,
            validation: None,
            view: None,
            operation_id: None,
        }
    }

    /// Construct a mutation result.
    pub fn mutation(draft_revision: impl Into<String>) -> Self {
        Self {
            result: None,
            draft_revision: Some(draft_revision.into()),
            validation: None,
            view: None,
            operation_id: None,
        }
    }

    /// Construct an operation-start result.
    pub fn operation(operation_id: impl Into<String>) -> Self {
        Self {
            result: None,
            draft_revision: None,
            validation: None,
            view: None,
            operation_id: Some(operation_id.into()),
        }
    }
}

#[cfg(test)]
#[path = "invoke_ut.rs"]
mod tests;
