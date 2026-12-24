// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Transaction states, guarantees, journals and reports.

use serde::{Deserialize, Serialize};

/// Semantics guarantee of a plan step or transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionSemantics {
    /// Backend guarantees all steps atomic.
    Atomic,
    /// Steps may be undone by verified compensation.
    Compensating,
    /// At least one step cannot be undone.
    Irreversible,
}

impl TransactionSemantics {
    /// Return the weakest guarantee among `self` and `other`.
    pub const fn weakest(self, other: Self) -> Self {
        match (self, other) {
            (Self::Irreversible, _) | (_, Self::Irreversible) => Self::Irreversible,
            (Self::Compensating, _) | (_, Self::Compensating) => Self::Compensating,
            (Self::Atomic, Self::Atomic) => Self::Atomic,
        }
    }
}

/// Lifecycle state of a journaled transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionState {
    /// Transaction record created.
    Created,
    /// Schema, authorisation and preconditions are being checked.
    Validating,
    /// Resources, locks and snapshots are being prepared.
    Preparing,
    /// All participants prepared; no visible mutation yet.
    Prepared,
    /// Steps are being applied.
    Applying,
    /// Effects applied and waiting for explicit confirmation.
    AwaitingConfirmation,
    /// All steps verified and committed.
    Committed,
    /// Applied steps are being compensated in reverse order.
    Compensating,
    /// Previous observable state was restored and verified.
    RolledBack,
    /// State cannot be resolved without operator recovery.
    RecoveryRequired,
    /// Failure with no externally visible effect.
    Failed,
    /// Unrecoverable or irreversible failure with actual state recorded.
    TerminalFailed,
}

/// Per-step outcome status in transaction summaries and reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Step is recorded but not yet prepared.
    Pending,
    /// Step resources and snapshots are prepared.
    Prepared,
    /// Step is currently applying.
    Applying,
    /// Step was applied and verified.
    Applied,
    /// Step was skipped.
    Skipped,
    /// Step failed before or during application.
    Failed,
    /// Step compensation is running.
    Compensating,
    /// Step compensation completed and verified.
    Compensated,
    /// Step compensation failed and requires recovery.
    CompensationFailed,
    /// Step outcome requires recovery verification.
    RecoveryRequired,
}

/// Recovery status attached to a transaction report or summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryStatus {
    /// Whether operator recovery is required.
    pub required: bool,
    /// Optional diagnostic message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Rollback availability and bound opaque token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackInfo {
    /// Whether rollback is currently available.
    pub available: bool,
    /// Opaque rollback token, only issued when rollback is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Semantics of the rollback/compensation operation.
    pub semantics: TransactionSemantics,
}

/// One transaction step outcome in a summary or report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionStep {
    /// Stable step id.
    pub step_id: String,
    /// Owning class/module id.
    pub owner: String,
    /// Target resource or field path.
    pub target: String,
    /// Step semantics.
    pub semantics: TransactionSemantics,
    /// Actual step status.
    pub status: StepStatus,
    /// Optional diagnostic message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Final transaction report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionReport {
    /// Whether all steps applied and verified.
    pub applied: bool,
    /// Final transaction state.
    pub state: TransactionState,
    /// New opaque class revision, when a state change was verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Actual step outcomes.
    #[serde(default)]
    pub steps: Vec<TransactionStep>,
    /// Rollback availability and token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackInfo>,
    /// Recovery status, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<RecoveryStatus>,
}

/// Journal summary returned by `transaction_get` and listed by `transaction_list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionSummary {
    /// Opaque transaction id.
    pub transaction_id: String,
    /// Current transaction state.
    pub state: TransactionState,
    /// Owning classes/modules.
    pub classes: Vec<String>,
    /// Authenticated principal that started the transaction.
    pub principal: String,
    /// Originating session id, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Base class revision, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<String>,
    /// New class revision, once verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_revision: Option<String>,
    /// Step statuses.
    #[serde(default)]
    pub steps: Vec<TransactionStep>,
    /// Overall transaction semantics.
    pub semantics: TransactionSemantics,
    /// Confirmation deadline, when awaiting confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_deadline: Option<String>,
    /// Final report, once available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<TransactionReport>,
    /// Rollback availability and token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackInfo>,
    /// Recovery status, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<RecoveryStatus>,
}

#[cfg(test)]
#[path = "record_ut.rs"]
mod tests;
