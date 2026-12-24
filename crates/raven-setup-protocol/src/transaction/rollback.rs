// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Explicit rollback request and result.

use serde::{Deserialize, Serialize};

use super::record::TransactionState;

/// Parameters of `rollback`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackParams {
    /// Transaction id.
    pub transaction_id: String,
    /// Opaque rollback token bound to transaction and principal.
    pub token: String,
}

/// Result of `rollback`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackResult {
    /// Id of the rollback transaction or operation.
    pub id: String,
    /// Resulting state.
    pub state: TransactionState,
}

#[cfg(test)]
#[path = "rollback_ut.rs"]
mod tests;
