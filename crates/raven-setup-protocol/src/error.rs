// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Stable protocol error codes and typed error payloads.

use core::fmt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Stable protocol error code carried by [`ProtocolError`].
///
/// The names are the wire strings from `protocol.md` section 1. [`ErrorCode::Busy`] is included
/// because `transactions.md` section 3 names `EBUSY` for lock contention; it does not replace the
/// stable `ECONFLICT` code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ErrorCode {
    /// Request shape, unknown method or argument usage is invalid.
    #[serde(rename = "EUSAGE")]
    Usage,
    /// The requested class, module, capability or service is unavailable.
    #[serde(rename = "EUNAVAILABLE")]
    Unavailable,
    /// Authentication failed or no caller identity is bound.
    #[serde(rename = "EAUTH")]
    Auth,
    /// The authenticated caller is not authorised for the operation.
    #[serde(rename = "EDENIED")]
    Denied,
    /// Input or configuration validation failed.
    #[serde(rename = "EVALIDATION")]
    Validation,
    /// Optimistic or resource conflict.
    #[serde(rename = "ECONFLICT")]
    Conflict,
    /// The class revision changed and the plan or draft is stale.
    #[serde(rename = "ESTALE")]
    Stale,
    /// The plan was already consumed by an earlier apply.
    #[serde(rename = "EPLANCONSUMED")]
    PlanConsumed,
    /// The capability or operation is not supported by this backend.
    #[serde(rename = "EUNSUPPORTED")]
    Unsupported,
    /// A required presentation feature is unsupported by this frontend.
    #[serde(rename = "EUNSUPPORTEDVIEW")]
    UnsupportedView,
    /// Protocol family or version negotiation failed.
    #[serde(rename = "EPROTO")]
    Proto,
    /// Applying a transaction failed.
    #[serde(rename = "EAPPLY")]
    Apply,
    /// A transaction failed after some externally visible steps were applied.
    #[serde(rename = "EPARTIAL")]
    Partial,
    /// Compensation or explicit rollback failed.
    #[serde(rename = "EROLLBACK")]
    Rollback,
    /// Interrupted or partial state requires recovery.
    #[serde(rename = "ERECOVERY")]
    Recovery,
    /// An asynchronous operation failed.
    #[serde(rename = "EOPERATION")]
    Operation,
    /// The operation or transaction was cancelled.
    #[serde(rename = "ECANCELLED")]
    Cancelled,
    /// Confirmation or another pending condition is required before proceeding.
    #[serde(rename = "EPENDING")]
    Pending,
    /// The optional agent service or frontend is disabled.
    #[serde(rename = "EAGENTDISABLED")]
    AgentDisabled,
    /// The durable journal could not be written, verified or recovered.
    #[serde(rename = "EJOURNAL")]
    Journal,
    /// A resource lock is held by another transaction.
    #[serde(rename = "EBUSY")]
    Busy,
}

impl ErrorCode {
    /// Every stable error code in the revision 1 protocol.
    pub const ALL: [Self; 21] = [
        Self::Usage,
        Self::Unavailable,
        Self::Auth,
        Self::Denied,
        Self::Validation,
        Self::Conflict,
        Self::Stale,
        Self::PlanConsumed,
        Self::Unsupported,
        Self::UnsupportedView,
        Self::Proto,
        Self::Apply,
        Self::Partial,
        Self::Rollback,
        Self::Recovery,
        Self::Operation,
        Self::Cancelled,
        Self::Pending,
        Self::AgentDisabled,
        Self::Journal,
        Self::Busy,
    ];

    /// The stable wire spelling of this code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "EUSAGE",
            Self::Unavailable => "EUNAVAILABLE",
            Self::Auth => "EAUTH",
            Self::Denied => "EDENIED",
            Self::Validation => "EVALIDATION",
            Self::Conflict => "ECONFLICT",
            Self::Stale => "ESTALE",
            Self::PlanConsumed => "EPLANCONSUMED",
            Self::Unsupported => "EUNSUPPORTED",
            Self::UnsupportedView => "EUNSUPPORTEDVIEW",
            Self::Proto => "EPROTO",
            Self::Apply => "EAPPLY",
            Self::Partial => "EPARTIAL",
            Self::Rollback => "EROLLBACK",
            Self::Recovery => "ERECOVERY",
            Self::Operation => "EOPERATION",
            Self::Cancelled => "ECANCELLED",
            Self::Pending => "EPENDING",
            Self::AgentDisabled => "EAGENTDISABLED",
            Self::Journal => "EJOURNAL",
            Self::Busy => "EBUSY",
        }
    }

    /// Provisional CLI exit status for this error, pinned with the revision 1 protocol (A1).
    ///
    /// `0` is never returned for an error. The mapping follows `frontends.md` section 2:
    /// `1` operation/apply/rollback failure, `2` usage/schema/parse error, `3` authentication or
    /// authorisation denied, `4` stale/conflict/pending confirmation, and `5`
    /// unavailable/incompatible/recovery required.
    pub const fn exit_status(self) -> u8 {
        match self {
            Self::Usage | Self::Validation => 2,
            Self::Auth | Self::Denied => 3,
            Self::Conflict | Self::Stale | Self::PlanConsumed | Self::Pending | Self::Busy => 4,
            Self::Unavailable
            | Self::Unsupported
            | Self::UnsupportedView
            | Self::Proto
            | Self::Recovery
            | Self::AgentDisabled => 5,
            Self::Apply
            | Self::Partial
            | Self::Rollback
            | Self::Operation
            | Self::Cancelled
            | Self::Journal => 1,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Typed error payload carried in a failed response envelope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProtocolError {
    /// Stable error code.
    pub code: ErrorCode,
    /// Human-readable message; never contains plaintext secrets.
    pub message: String,
    /// Optional class identity associated with the error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// Optional session identity associated with the error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Additive structured details; never contains plaintext secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl ProtocolError {
    /// Construct an error with a stable code and message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            class: None,
            session: None,
            details: None,
        }
    }

    /// Attach the class identity.
    pub fn with_class(mut self, class: impl Into<String>) -> Self {
        self.class = Some(class.into());
        self
    }

    /// Attach the session identity.
    pub fn with_session(mut self, session: impl Into<String>) -> Self {
        self.session = Some(session.into());
        self
    }

    /// Attach structured details.
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ProtocolError {}

#[cfg(test)]
#[path = "error_ut.rs"]
mod tests;
