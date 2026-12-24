// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! logd/syslogd service configuration and observed telemetry status.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{BINDING_EXTENSION, action_node, section_node, text_node, view_node};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::manifest::manifest;

/// One logging service observed from the service manifest/enable set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogService {
    /// Whether a manifest exists for this service.
    pub configured: bool,
    /// Whether the service is enabled in the service enable set.
    pub enabled: bool,
    /// Executable path declared by the manifest.
    pub exec: Option<String>,
}

/// Observed telemetry service status. OpenTelemetry is intentionally absent until a real backend exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryStatus {
    /// `logd` status.
    pub logd: LogService,
    /// `syslogd` status.
    pub syslogd: LogService,
    /// OpenTelemetry is not implemented in this tree.
    pub opentelemetry: bool,
}

/// Telemetry configuration backend.
pub trait TelemetryBackend: Send {
    /// Read current logd/syslogd service status.
    fn status(&self) -> Result<TelemetryStatus, ProtocolError>;
    /// Enable or disable one logging service.
    fn set_service(&self, name: &str, enabled: bool) -> Result<(), ProtocolError>;
}

/// Live backend backed by `/etc/services.d` and `/etc/raven/services.enable`.
#[derive(Clone, Debug)]
pub struct LiveTelemetryBackend {
    root: PathBuf,
}

impl LiveTelemetryBackend {
    /// Construct a live backend rooted at `/`.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
        }
    }

    /// Construct a backend rooted at `root` (tests and image assembly).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root used for service configuration.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Default for LiveTelemetryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryBackend for LiveTelemetryBackend {
    fn status(&self) -> Result<TelemetryStatus, ProtocolError> {
        let services = raven_config::load_service_state(&self.root).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot load services: {error}"),
            )
        })?;
        let service = |name: &str| {
            services
                .manifests
                .iter()
                .find(|manifest| manifest.name == name)
                .map(|manifest| LogService {
                    configured: true,
                    enabled: manifest.enable,
                    exec: Some(manifest.exec.clone()),
                })
                .unwrap_or(LogService {
                    configured: false,
                    enabled: false,
                    exec: None,
                })
        };
        Ok(TelemetryStatus {
            logd: service("logd"),
            syslogd: service("syslogd"),
            opentelemetry: false,
        })
    }

    fn set_service(&self, name: &str, enabled: bool) -> Result<(), ProtocolError> {
        if !matches!(name, "logd" | "syslogd") {
            return Err(ProtocolError::new(
                ErrorCode::Usage,
                format!("unsupported logging service `{name}`"),
            ));
        }
        raven_config::set_enabled(&self.root, name, enabled).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Apply,
                format!("cannot update service `{name}`: {error}"),
            )
        })?;
        Ok(())
    }
}

/// Telemetry module implementation.
pub struct TelemetryModule {
    backend: Box<dyn TelemetryBackend>,
}

impl TelemetryModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl TelemetryBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveTelemetryBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let status = CapabilityDescriptor {
            id: "telemetry.status".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show logging service status".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let services = CapabilityDescriptor {
            id: "telemetry.services".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Enable or disable logd/syslogd".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "logd": {"type": "boolean"},
                    "syslogd": {"type": "boolean"}
                },
                "minProperties": 1,
                "additionalProperties": false
            }),
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        };
        DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page("telemetry", "Telemetry", 10)?
            .capability(status)?
            .capability(services)
            .map(|builder| builder.build())
    }

    fn persistent_from_status(status: &TelemetryStatus) -> Value {
        json!({
            "logd": status.logd.enabled,
            "syslogd": status.syslogd.enabled
        })
    }
}

impl SetupModule for TelemetryModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let status = self.backend.status()?;
        let persistent = Self::persistent_from_status(&status);
        let observed = serde_json::to_value(&status).map_err(|error| {
            ProtocolError::new(ErrorCode::Operation, format!("telemetry state: {error}"))
        })?;
        Ok(ProbeResult {
            class: "telemetry".to_owned(),
            revision: revision_for(&persistent),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed,
            running: persistent.clone(),
            persistent,
            differences: Vec::new(),
            updated_at: timestamp(),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        if page != "telemetry" {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown telemetry page `{page}`"),
            ));
        }
        let status = self.backend.status()?;
        let logd_enabled = draft
            .get("logd")
            .and_then(Value::as_bool)
            .unwrap_or(status.logd.enabled);
        let syslogd_enabled = draft
            .get("syslogd")
            .and_then(Value::as_bool)
            .unwrap_or(status.syslogd.enabled);
        let summary = text_node(
            "telemetry_summary",
            "Logging",
            json!(format!(
                "logd={} syslogd={} opentelemetry=unavailable",
                status.logd.enabled, status.syslogd.enabled
            )),
        )?;
        let mut logd = view_node("telemetry_logd", ViewNodeKind::Boolean)?;
        logd.label = Some("logd".to_owned());
        logd.value = Some(json!(logd_enabled));
        logd.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "telemetry.services", "argument": "logd"}),
        );
        let mut syslogd = view_node("telemetry_syslogd", ViewNodeKind::Boolean)?;
        syslogd.label = Some("syslogd".to_owned());
        syslogd.value = Some(json!(syslogd_enabled));
        syslogd.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "telemetry.services", "argument": "syslogd"}),
        );
        let action = action_node(
            "telemetry_apply",
            "Apply logging services",
            "telemetry.services",
            Some(json!({"logd": logd_enabled, "syslogd": syslogd_enabled})),
        )?;
        let section = section_node(
            "telemetry_section",
            "Telemetry",
            vec![summary, logd, syslogd, action],
        )?;
        Ok(ViewBuilder::new("System > Telemetry")
            .push(section)?
            .build())
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "telemetry.status" => Ok(InvokeResult::query(
                serde_json::to_value(self.backend.status()?).map_err(|error| {
                    ProtocolError::new(ErrorCode::Operation, format!("telemetry status: {error}"))
                })?,
            )),
            "telemetry.services" => {
                let object = arguments.as_object().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "arguments must be an object")
                })?;
                if object.is_empty() {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "at least one service setting is required",
                    ));
                }
                for key in object.keys() {
                    if !matches!(key.as_str(), "logd" | "syslogd") {
                        return Err(ProtocolError::new(
                            ErrorCode::Validation,
                            format!("unsupported telemetry service `{key}`"),
                        ));
                    }
                }
                for value in object.values() {
                    if !value.is_boolean() {
                        return Err(ProtocolError::new(
                            ErrorCode::Validation,
                            "service enable values must be boolean",
                        ));
                    }
                }
                let current = self.backend.status()?;
                let mut next = Self::persistent_from_status(&current);
                if let Some(target) = next.as_object_mut() {
                    for (key, value) in object {
                        target.insert(key.clone(), value.clone());
                    }
                }
                *draft = next;
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown telemetry capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let mut errors = Vec::new();
        let valid = match draft.as_object() {
            Some(object) => {
                let mut ok = true;
                for (key, value) in object {
                    if !matches!(key.as_str(), "logd" | "syslogd") {
                        errors.push(ValidationIssue {
                            path: Some(key.clone()),
                            code: Some("unsupported".to_owned()),
                            message: format!("unsupported telemetry service `{key}`"),
                        });
                        ok = false;
                    } else if !value.is_boolean() {
                        errors.push(ValidationIssue {
                            path: Some(key.clone()),
                            code: Some("type".to_owned()),
                            message: "service enable value must be boolean".to_owned(),
                        });
                        ok = false;
                    }
                }
                ok
            }
            None => {
                errors.push(ValidationIssue {
                    path: None,
                    code: Some("type".to_owned()),
                    message: "telemetry draft must be an object".to_owned(),
                });
                false
            }
        };
        Ok(ValidationResult {
            valid,
            errors,
            warnings: Vec::new(),
            draft_revision: "draft".to_owned(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let before = base.persistent.clone();
        let mut diff = Vec::new();
        let mut steps = Vec::new();
        for key in ["logd", "syslogd"] {
            let old = before.get(key).and_then(Value::as_bool);
            let new = draft.get(key).and_then(Value::as_bool);
            if old == new {
                continue;
            }
            diff.push(PlanDiffEntry {
                target: key.to_owned(),
                action: "set".to_owned(),
                field: Some(key.to_owned()),
                before: old.map(Value::Bool),
                after: new.map(Value::Bool),
                sensitive: false,
            });
            steps.push(PlanStep {
                step_id: format!("telemetry.{key}"),
                owner: "raven-module-telemetry".to_owned(),
                target: key.to_owned(),
                action: "set".to_owned(),
                field: Some(key.to_owned()),
                before: old.map(Value::Bool),
                after: new.map(Value::Bool),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec![format!("service:{key}")],
                depends_on: Vec::new(),
            });
        }
        Ok(ModulePlan {
            diff,
            steps,
            targets: Vec::new(),
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        Ok(Self::persistent_from_status(&self.backend.status()?))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let current = Self::persistent_from_status(&self.backend.status()?);
        for key in ["logd", "syslogd"] {
            let Some(enabled) = draft.get(key).and_then(Value::as_bool) else {
                continue;
            };
            if current.get(key).and_then(Value::as_bool) != Some(enabled) {
                self.backend.set_service(key, enabled)?;
            }
        }
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        for key in ["logd", "syslogd"] {
            if let Some(enabled) = prepared.get(key).and_then(Value::as_bool) {
                self.backend.set_service(key, enabled)?;
            }
        }
        Ok(())
    }
}

fn revision_for(persistent: &Value) -> String {
    let text = serde_json::to_string(persistent).unwrap_or_default();
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("rev-{hash:016x}")
}

fn timestamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format!("@{seconds}")
}

#[cfg(test)]
#[path = "module_ut.rs"]
mod tests;
