// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Append-only in-memory audit attribution records.

use serde::Serialize;
use serde_json::Value;

use crate::wire::ErrorCode;

/// One audit record. Secrets are never stored in plaintext.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AuditRecord {
    /// Authenticated principal.
    pub principal: String,
    /// Whether the caller is the optional agent frontend.
    pub agent: bool,
    /// Stable action/method name.
    pub action: String,
    /// Affected class, when applicable.
    pub class: Option<String>,
    /// Session id, when applicable.
    pub session: Option<String>,
    /// Capability id, when applicable.
    pub capability: Option<String>,
    /// Module id, when applicable.
    pub module: Option<String>,
    /// Opaque revision observed, when applicable.
    pub revision: Option<String>,
    /// Plan id, when applicable.
    pub plan_id: Option<String>,
    /// Transaction id, when applicable.
    pub transaction_id: Option<String>,
    /// Operation id, when applicable.
    pub operation_id: Option<String>,
    /// Stable outcome (`ok`, `denied`, `stale`, `failed`, ...).
    pub outcome: String,
    /// Error code, when the action failed.
    pub error_code: Option<ErrorCode>,
    /// Optional redacted details.
    pub details: Option<Value>,
}

impl AuditRecord {
    /// Start an audit record with minimal attribution.
    pub fn new(principal: impl Into<String>, agent: bool, action: impl Into<String>) -> Self {
        Self {
            principal: principal.into(),
            agent,
            action: action.into(),
            class: None,
            session: None,
            capability: None,
            module: None,
            revision: None,
            plan_id: None,
            transaction_id: None,
            operation_id: None,
            outcome: "ok".to_owned(),
            error_code: None,
            details: None,
        }
    }
}

/// Append-only audit log.
#[derive(Clone, Debug, Default)]
pub struct AuditLog {
    records: Vec<AuditRecord>,
}

impl AuditLog {
    /// Create an empty audit log.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one record.
    pub fn record(&mut self, record: AuditRecord) {
        self.records.push(record);
    }

    /// All records in append order.
    pub fn records(&self) -> &[AuditRecord] {
        &self.records
    }
}

#[cfg(test)]
#[path = "audit_ut.rs"]
mod tests;
