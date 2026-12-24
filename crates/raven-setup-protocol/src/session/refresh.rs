// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Draft refresh policy, conflict details and refresh messages.

use serde::{Deserialize, Serialize};

use super::view::View;

/// Draft refresh policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshPolicy {
    /// Replace the draft with the observed state.
    Replace,
    /// Merge unchanged draft fields with observed state.
    Merge,
}

/// Conflict details returned when a draft or plan is stale.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictDetails {
    /// Opaque revision expected by the caller.
    pub expected: String,
    /// Opaque current authoritative revision.
    pub current: String,
    /// Optional human-readable explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Parameters of `refresh`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshParams {
    /// Session id.
    pub session: String,
    /// Optional merge/replace policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<RefreshPolicy>,
}

/// Result of `refresh`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RefreshResult {
    /// Opaque current class revision.
    pub revision: String,
    /// Opaque resulting draft revision.
    pub draft_revision: String,
    /// Conflict details when the stale draft could not be merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<ConflictDetails>,
    /// Optional updated view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
}

#[cfg(test)]
#[path = "refresh_ut.rs"]
mod tests;
