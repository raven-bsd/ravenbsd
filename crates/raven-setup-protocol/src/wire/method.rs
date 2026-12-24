// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Protocol method names carried by request envelopes.

use core::fmt;
use serde::{Deserialize, Serialize};

/// Protocol method names carried by a request envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Negotiate protocol version and client features.
    Hello,
    /// List installed modules and extensions without activating code.
    Catalog,
    /// Activate a class module if needed and return its descriptor.
    Describe,
    /// Return one capability's JSON Schema and action metadata.
    Schema,
    /// Explicitly activate a module.
    Activate,
    /// Explicitly deactivate a module.
    Deactivate,
    /// Report registry and module health without starting inactive modules.
    Health,
    /// Subscribe to registry, operation, transaction and session events.
    Subscribe,
    /// Open a revision-bound draft session for one class.
    OpenSession,
    /// Close a draft session.
    CloseSession,
    /// Observe class state categories and the opaque class revision.
    Probe,
    /// Render one declarative page view for a session.
    View,
    /// Invoke a typed query, mutation or operation capability.
    Invoke,
    /// Validate a session draft without mutation.
    Validate,
    /// Produce a one-use plan bound to base and draft revisions.
    Plan,
    /// Re-probe authoritative state and refresh a session draft.
    Refresh,
    /// Atomically consume a plan and start a journaled transaction.
    Apply,
    /// Inspect a transaction journal record.
    TransactionGet,
    /// List bounded transaction summaries for an authorised caller.
    TransactionList,
    /// Confirm an awaiting-confirmation transaction before its deadline.
    Confirm,
    /// Explicitly roll back or compensate a transaction with its rollback token.
    Rollback,
    /// Inspect an asynchronous operation record.
    OperationGet,
    /// List asynchronous operation records.
    OperationList,
    /// Request cancellation of an asynchronous operation.
    OperationCancel,
}

impl Method {
    /// The stable wire spelling of this method.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hello => "hello",
            Self::Catalog => "catalog",
            Self::Describe => "describe",
            Self::Schema => "schema",
            Self::Activate => "activate",
            Self::Deactivate => "deactivate",
            Self::Health => "health",
            Self::Subscribe => "subscribe",
            Self::OpenSession => "open_session",
            Self::CloseSession => "close_session",
            Self::Probe => "probe",
            Self::View => "view",
            Self::Invoke => "invoke",
            Self::Validate => "validate",
            Self::Plan => "plan",
            Self::Refresh => "refresh",
            Self::Apply => "apply",
            Self::TransactionGet => "transaction_get",
            Self::TransactionList => "transaction_list",
            Self::Confirm => "confirm",
            Self::Rollback => "rollback",
            Self::OperationGet => "operation_get",
            Self::OperationList => "operation_list",
            Self::OperationCancel => "operation_cancel",
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[cfg(test)]
#[path = "method_ut.rs"]
mod tests;
