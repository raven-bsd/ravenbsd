// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Transaction inspection and confirmation commands.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::record::TransactionSummary;

/// Parameters of `transaction_get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionGetParams {
    /// Transaction id.
    pub transaction_id: String,
}

/// Parameters of `transaction_list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransactionListParams {
    /// Optional filter object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Value>,
}

/// Result of `transaction_list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionListResult {
    /// Bounded transaction summaries for an authorised caller.
    pub transactions: Vec<TransactionSummary>,
}

/// Parameters of `confirm`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmParams {
    /// Transaction id.
    pub transaction_id: String,
}

#[cfg(test)]
#[path = "commands_ut.rs"]
mod tests;
