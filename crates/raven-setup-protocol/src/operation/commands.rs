// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Operation inspection, listing and cancellation commands.

use serde::{Deserialize, Serialize};

use super::status::{OperationState, OperationStatus};

/// Parameters of `operation_get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationGetParams {
    /// Operation id.
    pub operation_id: String,
}

/// Parameters of `operation_list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationListParams {
    /// Optional owner filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

/// Result of `operation_list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OperationListResult {
    /// Bounded operation records.
    pub operations: Vec<OperationStatus>,
}

/// Parameters of `operation_cancel`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationCancelParams {
    /// Operation id.
    pub operation_id: String,
}

/// Result of `operation_cancel`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationCancelResult {
    /// Operation id.
    pub operation_id: String,
    /// State after the cancellation request.
    pub state: OperationState,
    /// Cancellation phase entered, when accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellation_phase: Option<String>,
}

#[cfg(test)]
#[path = "commands_ut.rs"]
mod tests;
