// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Revision-bound plans, semantic diffs and executable steps.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::transaction::TransactionSemantics;

/// Parameters of `plan`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanParams {
    /// Session id.
    pub session: String,
}

/// One change entry in a plan diff.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanDiffEntry {
    /// Target resource or field path.
    pub target: String,
    /// Action name.
    pub action: String,
    /// Field name, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Value before the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    /// Value after the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
    /// Whether the value is secret and redacted in output.
    #[serde(default)]
    pub sensitive: bool,
}

/// One executable plan step with owner, target and semantics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanStep {
    /// Stable step id within the plan.
    pub step_id: String,
    /// Owning class/module id.
    pub owner: String,
    /// Target resource or field path.
    pub target: String,
    /// Action name.
    pub action: String,
    /// Field name, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Value before the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    /// Value after the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
    /// Whether the value is secret and redacted in output.
    #[serde(default)]
    pub sensitive: bool,
    /// Step semantics guarantee.
    pub semantics: TransactionSemantics,
    /// Resource keys owned by the step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    /// Step ids or owner/resource dependencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
}

/// Plan-level confirmation requirement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanConfirmation {
    /// Whether apply enters confirmed-commit confirmation.
    pub required: bool,
    /// Minimum deadline in seconds, when confirmation is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_seconds: Option<u64>,
    /// Maximum deadline in seconds, when confirmation is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_seconds: Option<u64>,
}

/// Result of `plan`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanResult {
    /// Opaque one-use plan id.
    pub plan_id: String,
    /// Opaque base class revision the plan was built from.
    pub base_revision: String,
    /// Opaque draft revision the plan was built from.
    pub draft_revision: String,
    /// Human-facing semantic diff entries.
    #[serde(default)]
    pub diff: Vec<PlanDiffEntry>,
    /// Executable steps with owners and semantics.
    #[serde(default)]
    pub steps: Vec<PlanStep>,
    /// Resource/class targets.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Non-blocking warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Overall semantics, the weakest guarantee of all steps.
    pub semantics: TransactionSemantics,
    /// Confirmation requirement, when any step needs confirmed commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<PlanConfirmation>,
    /// RFC 3339 expiry timestamp.
    pub expires: String,
}

#[cfg(test)]
#[path = "plan_ut.rs"]
mod tests;
