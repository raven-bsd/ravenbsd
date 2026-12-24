// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Session open/close parameters and initial session state.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::view::View;

/// Parameters of `open_session`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenSessionParams {
    /// Class id.
    pub class: String,
}

/// Parameters of `close_session`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionParams {
    /// Session id.
    pub session: String,
}

/// Result of `open_session`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenSessionResult {
    /// Opaque session id.
    pub session: String,
    /// Opaque authoritative class revision bound to the session.
    pub revision: String,
    /// Opaque draft revision.
    pub draft_revision: String,
    /// Initial state combined for the session.
    pub state: Value,
    /// Optional initial view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
}

#[cfg(test)]
#[path = "lifecycle_ut.rs"]
mod tests;
