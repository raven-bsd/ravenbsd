// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Plan application and confirmed-commit result.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::transaction::{RollbackInfo, TransactionState};

/// Parameters of `apply`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplyParams {
    /// Session id.
    pub session: String,
    /// Plan id.
    pub plan_id: String,
    /// Base class revision the plan is bound to.
    pub base_revision: String,
    /// Draft revision the plan is bound to.
    pub draft_revision: String,
    /// Optional approval token/policy metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Value>,
}

/// Result of `apply`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApplyResult {
    /// Opaque transaction id.
    pub transaction_id: String,
    /// Current transaction state.
    pub state: TransactionState,
    /// Confirmation deadline, when awaiting confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    /// Rollback availability, when defined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackInfo>,
    /// Optional short summary for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[cfg(test)]
#[path = "apply_ut.rs"]
mod tests;
