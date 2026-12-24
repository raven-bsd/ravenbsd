// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Durable journal records for transactions and asynchronous operations.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::operation::{OperationProgress, OperationState};
use crate::session::PlanStep;
use crate::transaction::{
    RollbackInfo, StepStatus, TransactionReport, TransactionSemantics, TransactionState,
};
use crate::wire::ProtocolError;

/// One durable journal record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum JournalRecord {
    /// Transaction journal record.
    Transaction(TransactionJournal),
    /// Asynchronous operation journal record.
    Operation(OperationJournal),
}

impl JournalRecord {
    /// Stable record id (transaction id or operation id).
    pub fn id(&self) -> &str {
        match self {
            Self::Transaction(record) => &record.id,
            Self::Operation(record) => &record.id,
        }
    }

    /// Record kind name.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Transaction(_) => "transaction",
            Self::Operation(_) => "operation",
        }
    }

    /// Last-update timestamp.
    pub fn updated_at(&self) -> u64 {
        match self {
            Self::Transaction(record) => record.updated_at,
            Self::Operation(record) => record.updated_at,
        }
    }

    /// Whether retention cleanup may delete this record at `cutoff`.
    pub fn removable_at(&self, cutoff: u64) -> bool {
        if self.updated_at() > cutoff {
            return false;
        }
        match self {
            Self::Transaction(record) => matches!(
                record.state,
                TransactionState::Committed
                    | TransactionState::RolledBack
                    | TransactionState::Failed
            ),
            Self::Operation(record) => matches!(
                record.state,
                OperationState::Succeeded
                    | OperationState::Failed
                    | OperationState::Cancelled
                    | OperationState::RolledBack
            ),
        }
    }
}

/// Durable transaction record written ahead of every externally visible phase/step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransactionJournal {
    /// Opaque transaction id.
    pub id: String,
    /// Current lifecycle state.
    pub state: TransactionState,
    /// Participating classes.
    pub classes: Vec<String>,
    /// Participating module ids.
    pub module_ids: Vec<String>,
    /// Authenticated principal that started the transaction.
    pub principal: String,
    /// Whether the caller is the agent frontend.
    pub agent: bool,
    /// Originating session id, when applicable.
    pub session: Option<String>,
    /// Base revisions per class.
    pub base_revisions: BTreeMap<String, String>,
    /// Draft revision, when applicable.
    pub draft_revision: Option<String>,
    /// One-use plan id, when applicable.
    pub plan_id: Option<String>,
    /// Hash binding the consumed plan.
    pub plan_hash: String,
    /// Planned steps, with sensitive values redacted.
    pub steps: Vec<PlanStep>,
    /// Per-step statuses.
    pub step_statuses: Vec<StepStatus>,
    /// Overall semantics guarantee.
    pub semantics: TransactionSemantics,
    /// Confirmation deadline (epoch seconds), when awaiting confirmation.
    pub confirmation_deadline: Option<u64>,
    /// Configured confirmation window in seconds.
    pub confirmation_seconds: Option<u64>,
    /// Per-module prepared/snapshot tokens (never plaintext secrets).
    pub prepared: BTreeMap<String, Value>,
    /// Rollback availability and bound token.
    pub rollback: Option<RollbackInfo>,
    /// New opaque revision, once observed after apply.
    pub new_revision: Option<String>,
    /// Final transaction report, once resolved.
    pub report: Option<TransactionReport>,
    /// Last error, if any.
    pub error: Option<ProtocolError>,
    /// Whether recovery requires operator attention.
    pub recovery_marker: bool,
    /// Creation timestamp.
    pub created_at: u64,
    /// Last-update timestamp.
    pub updated_at: u64,
}

/// Durable asynchronous operation record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OperationJournal {
    /// Unique operation id.
    pub id: String,
    /// Operation kind.
    pub kind: String,
    /// Owner principal/session description.
    pub owner: String,
    /// Authenticated principal that started the operation.
    pub principal: String,
    /// Whether the caller is the agent frontend.
    pub agent: bool,
    /// Originating transaction id, when applicable.
    pub transaction_id: Option<String>,
    /// Current lifecycle state.
    pub state: OperationState,
    /// Current internal phase.
    pub phase: String,
    /// Current progress.
    pub progress: OperationProgress,
    /// Whether cancellation can currently be requested.
    pub cancellable: bool,
    /// Phases in which cancellation is accepted.
    pub cancellable_phases: Vec<String>,
    /// Cancellation phase entered, when accepted.
    pub cancellation_phase: Option<String>,
    /// Result payload, once succeeded.
    pub result: Option<Value>,
    /// Failure payload, once failed.
    pub error: Option<ProtocolError>,
    /// Monotonic progress/event sequence.
    pub sequence: u64,
    /// Creation timestamp.
    pub created_at: u64,
    /// Last-update timestamp.
    pub updated_at: u64,
}

#[cfg(test)]
#[path = "record_ut.rs"]
mod tests;
