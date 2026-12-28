// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! In-process module backend contract used by the registry and control plane.

use serde_json::Value;

use crate::catalog::ClassDescriptor;
use crate::sdk::ModuleManifest;
use crate::session::{
    InvokeResult, PlanConfirmation, PlanDiffEntry, PlanStep, ProbeResult, ValidationResult, View,
};
use crate::transaction::TransactionSemantics;
use crate::wire::ProtocolError;

/// Plan proposal returned by a module backend.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ModulePlan {
    /// Human-facing semantic diff entries.
    pub diff: Vec<PlanDiffEntry>,
    /// Executable steps owned by the module.
    pub steps: Vec<PlanStep>,
    /// Resource/class targets.
    pub targets: Vec<String>,
    /// Non-blocking warnings.
    pub warnings: Vec<String>,
    /// Overall plan semantics guarantee.
    pub semantics: TransactionSemantics,
    /// Confirmation requirement, when any step needs confirmed commit.
    pub confirmation: Option<PlanConfirmation>,
}

/// Result of applying one module segment.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModuleApplied {
    /// Whether the backend applied and verified its segment.
    pub applied: bool,
    /// Optional diagnostic message.
    pub message: Option<String>,
}

/// Domain provider contract implemented by preset modules and test doubles.
pub trait SetupModule {
    /// Advertise reversible preview support during the executable module handshake.
    fn supports_preview(&self) -> bool {
        false
    }

    /// Preview a validated change without persistence. None releases the session's preview.
    fn preview(
        &mut self,
        _session: &str,
        _change: Option<(&str, &Value)>,
    ) -> Result<(), ProtocolError> {
        Err(ProtocolError::new(
            crate::wire::ErrorCode::Unavailable,
            "module does not support preview",
        ))
    }
    /// Return the validated class descriptor.
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError>;
    /// Observe authoritative state and opaque revision.
    fn probe(&self) -> Result<ProbeResult, ProtocolError>;
    /// Render a declarative page view for the candidate draft.
    fn view(&self, _draft: &Value, _page: &str) -> Result<View, ProtocolError> {
        Ok(View {
            title: None,
            nodes: Vec::new(),
        })
    }
    /// Invoke a query or mutation capability against the candidate draft.
    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError>;
    /// Validate the candidate draft without mutating it.
    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError>;
    /// Produce a plan proposal from the current base and candidate draft.
    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError>;
    /// Capture a no-visible-effect snapshot/token before apply.
    fn prepare(&mut self, draft: &Value, steps: &[PlanStep]) -> Result<Value, ProtocolError>;
    /// Apply the prepared segment.
    fn apply(
        &mut self,
        draft: &Value,
        steps: &[PlanStep],
        prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError>;
    /// Compensate/rollback using the prepared snapshot.
    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError>;
    /// Whether the module backend is alive.
    fn is_healthy(&self) -> bool {
        true
    }
}

/// Factory that creates a backend instance for an installed manifest.
pub trait ModuleFactory {
    /// Create the backend for `manifest`.
    fn create(&self, manifest: &ModuleManifest) -> Result<Box<dyn SetupModule>, ProtocolError>;
}

impl<F> ModuleFactory for F
where
    F: Fn(&ModuleManifest) -> Result<Box<dyn SetupModule>, ProtocolError>,
{
    fn create(&self, manifest: &ModuleManifest) -> Result<Box<dyn SetupModule>, ProtocolError> {
        self(manifest)
    }
}
