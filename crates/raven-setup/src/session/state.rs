// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! State categories, probe results and opaque revisions.

use serde::{Deserialize, Serialize};
use serde_json::Value;

fn empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// State category supported by a class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateCategory {
    /// State reported by the authoritative service.
    Observed,
    /// Configuration currently effective in the running system.
    Running,
    /// Configuration retained across reboot.
    Persistent,
    /// Proposed session draft.
    Candidate,
}

/// One running-versus-persistent difference reported by `probe`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateDifference {
    /// Dotted configuration path.
    pub path: String,
    /// Running value.
    pub running: Value,
    /// Persistent value.
    pub persistent: Value,
}

/// Result of `probe`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbeResult {
    /// Class id.
    pub class: String,
    /// Opaque authoritative class revision.
    pub revision: String,
    /// State categories supported by the class.
    pub state_model: Vec<StateCategory>,
    /// Observed state.
    #[serde(default = "empty_object")]
    pub observed: Value,
    /// Running state.
    #[serde(default = "empty_object")]
    pub running: Value,
    /// Persistent state.
    #[serde(default = "empty_object")]
    pub persistent: Value,
    /// Explicit running-versus-persistent differences.
    #[serde(default)]
    pub differences: Vec<StateDifference>,
    /// RFC 3339 observation timestamp.
    pub updated_at: String,
}

/// Parameters of `probe`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeParams {
    /// Class id.
    pub class: String,
    /// Optional session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[cfg(test)]
#[path = "state_ut.rs"]
mod tests;
