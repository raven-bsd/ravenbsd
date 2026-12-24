// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Durable asynchronous operation status and progress.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::wire::ProtocolError;

/// Lifecycle state of a durable asynchronous operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    /// Accepted and queued.
    Queued,
    /// Actively executing.
    Running,
    /// Waiting for a transaction confirmation.
    WaitingConfirmation,
    /// Cancellation has been requested.
    Cancelling,
    /// Cancelled before completion.
    Cancelled,
    /// Completed successfully.
    Succeeded,
    /// Completed with failure.
    Failed,
    /// Rolled back after completion.
    RolledBack,
    /// Interrupted and requires recovery.
    RecoveryRequired,
}

/// Monotonic operation progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationProgress {
    /// Completed work units.
    pub done: u64,
    /// Total work units.
    pub total: u64,
    /// Unit name reported by the owner.
    pub unit: String,
    /// Optional human-readable phase message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Durable asynchronous operation record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OperationStatus {
    /// Unique operation id.
    pub id: String,
    /// Operation kind.
    pub kind: String,
    /// Owner principal/session description.
    pub owner: String,
    /// Originating transaction id, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
    /// Current lifecycle state.
    pub state: OperationState,
    /// Current progress.
    pub progress: OperationProgress,
    /// Whether cancellation can currently be requested.
    pub cancellable: bool,
    /// Phases in which cancellation is not accepted.
    #[serde(default)]
    pub cancellable_phases: Vec<String>,
    /// Result payload, once succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Failure payload, once failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ProtocolError>,
    /// RFC 3339 creation timestamp.
    pub created: String,
    /// RFC 3339 last-update timestamp.
    pub updated: String,
}

#[cfg(test)]
#[path = "status_ut.rs"]
mod tests;
