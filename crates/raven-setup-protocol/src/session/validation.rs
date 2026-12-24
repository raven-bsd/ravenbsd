// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Validation results and the validate method parameters.

use serde::{Deserialize, Serialize};

/// One validation error or warning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    /// Dotted path or field reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Stable issue code, when the module supplies one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Human-readable message.
    pub message: String,
}

/// Result of `validate` and validation summary in a view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationResult {
    /// Whether the draft is valid.
    pub valid: bool,
    /// Validation errors.
    #[serde(default)]
    pub errors: Vec<ValidationIssue>,
    /// Validation warnings.
    #[serde(default)]
    pub warnings: Vec<ValidationIssue>,
    /// Opaque draft revision validated.
    pub draft_revision: String,
}

/// Parameters of `validate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateParams {
    /// Session id.
    pub session: String,
}

#[cfg(test)]
#[path = "validation_ut.rs"]
mod tests;
