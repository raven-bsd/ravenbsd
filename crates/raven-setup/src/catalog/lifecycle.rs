// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Module activation, deactivation and health messages.

use serde::{Deserialize, Serialize};

use super::discovery::ModuleState;

/// Parameters of `activate` and `deactivate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleParams {
    /// Module id.
    pub module: String,
}

/// Result of lifecycle activation/deactivation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleResult {
    /// Module id.
    pub module: String,
    /// Resulting module state.
    pub state: ModuleState,
}

/// Parameters of `health`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthParams {
    /// Optional module id; absent requests all modules without activation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
}

/// Health of one module or the registry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleHealth {
    /// Module id, or `None` for control-plane health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// Lifecycle state.
    pub state: String,
    /// Optional diagnostic reason without secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Result of `health`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResult {
    /// Health entries.
    pub modules: Vec<ModuleHealth>,
}

#[cfg(test)]
#[path = "lifecycle_ut.rs"]
mod tests;
