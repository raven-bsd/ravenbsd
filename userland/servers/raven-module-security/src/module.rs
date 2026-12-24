// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `/etc/pf.conf` firewall configuration and validation through `raven-pfctl`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use raven_setup::catalog::{
    CapabilityDescriptor, CapabilityKind, ClassDescriptor, ConfirmedCommitDescriptor,
};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{BINDING_EXTENSION, action_node, section_node, text_node};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::manifest::manifest;

/// Security backend contract.
pub trait SecurityBackend: Send {
    /// Read the current pf.conf ruleset, or `None` when absent.
    fn read_rules(&self) -> Result<Option<String>, ProtocolError>;
    /// Atomically write the pf.conf ruleset or remove it when `None`.
    fn write_rules(&self, rules: Option<&str>) -> Result<(), ProtocolError>;
}

/// Live file backend rooted on the system or a test tree.
#[derive(Clone, Debug)]
pub struct LiveSecurityBackend {
    path: PathBuf,
}

impl LiveSecurityBackend {
    /// Production backend at `/etc/pf.conf`.
    pub fn new() -> Self {
        Self {
            path: PathBuf::from("/etc/pf.conf"),
        }
    }

    /// Backend with an explicit path.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Ruleset path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Default for LiveSecurityBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SecurityBackend for LiveSecurityBackend {
    fn read_rules(&self) -> Result<Option<String>, ProtocolError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot read {}: {error}", self.path.display()),
            )),
        }
    }

    fn write_rules(&self, rules: Option<&str>) -> Result<(), ProtocolError> {
        match rules {
            Some(rules) => {
                let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
                std::fs::create_dir_all(parent).map_err(|error| {
                    ProtocolError::new(
                        ErrorCode::Apply,
                        format!("cannot create {}: {error}", parent.display()),
                    )
                })?;
                let temp = self.path.with_file_name(format!(
                    ".{}.tmp-{}",
                    self.path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("pf.conf"),
                    std::process::id()
                ));
                let result = (|| -> Result<(), ProtocolError> {
                    let mut file = std::fs::OpenOptions::new()
                        .create(true)
                        .truncate(true)
                        .write(true)
                        .open(&temp)
                        .map_err(apply_io)?;
                    file.write_all(rules.as_bytes()).map_err(apply_io)?;
                    file.sync_all().map_err(apply_io)?;
                    drop(file);
                    std::fs::rename(&temp, &self.path).map_err(apply_io)?;
                    if let Ok(dir) = std::fs::File::open(parent) {
                        let _ = dir.sync_all();
                    }
                    Ok(())
                })();
                if result.is_err() {
                    let _ = std::fs::remove_file(&temp);
                }
                result
            }
            None => match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(apply_io(error)),
            },
        }
    }
}

fn apply_io(error: std::io::Error) -> ProtocolError {
    ProtocolError::new(ErrorCode::Apply, format!("pf.conf I/O error: {error}"))
}

/// Security module implementation.
pub struct SecurityModule {
    backend: Box<dyn SecurityBackend>,
}

impl SecurityModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl SecurityBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveSecurityBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let firewall = CapabilityDescriptor {
            id: "security.firewall".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show firewall ruleset status".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let rules = CapabilityDescriptor {
            id: "security.rules".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Set the pf.conf firewall ruleset".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "rules": {"type": "string"}
                },
                "required": ["rules"],
                "additionalProperties": false
            }),
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: Some(ConfirmedCommitDescriptor {
                supported: true,
                min_seconds: 1,
                max_seconds: 300,
            }),
        };
        let builder = DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page("firewall", "Firewall", 10)?
            .page("access_control", "Access Control", 20)?
            .capability(firewall)?
            .capability(rules)?;
        Ok(builder.supports_confirmed_commit(true).build())
    }

    fn validate_rules(rules: &str) -> Result<(), ProtocolError> {
        raven_pfctl::parse_config(rules)
            .map(|_| ())
            .map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Validation,
                    format!("pf.conf:{}: {}", error.line, error.message),
                )
            })
    }

    fn draft_rules(draft: &Value) -> Result<String, ProtocolError> {
        let rules = draft
            .get("rules")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "rules is required"))?;
        Self::validate_rules(rules)?;
        Ok(rules.to_owned())
    }
}

impl SetupModule for SecurityModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let rules = self.backend.read_rules()?.unwrap_or_default();
        let valid = Self::validate_rules(&rules).is_ok();
        let persistent = json!({"rules": rules});
        let observed = json!({
            "rules": rules,
            "valid": valid,
            "access_control": "unavailable"
        });
        Ok(ProbeResult {
            class: "security".to_owned(),
            revision: revision_for(&rules),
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
        let rules = self.backend.read_rules()?.unwrap_or_default();
        match page {
            "firewall" => {
                let draft_rules = draft
                    .get("rules")
                    .and_then(Value::as_str)
                    .unwrap_or(&rules)
                    .to_owned();
                let valid = Self::validate_rules(&draft_rules).is_ok();
                let mut rule_node = text_node("security_rules", "Rules", json!(draft_rules))?;
                rule_node.extensions.insert(
                    BINDING_EXTENSION.to_owned(),
                    json!({"capability": "security.rules", "argument": "rules"}),
                );
                let status = text_node(
                    "security_firewall_status",
                    "Status",
                    json!(if valid {
                        "valid pf.conf"
                    } else {
                        "invalid pf.conf"
                    }),
                )?;
                let action = action_node(
                    "security_apply_rules",
                    "Apply firewall rules",
                    "security.rules",
                    Some(json!({"rules": draft_rules})),
                )?;
                let section = section_node(
                    "security_firewall_section",
                    "Firewall",
                    vec![rule_node, status, action],
                )?;
                Ok(ViewBuilder::new("Security > Firewall")
                    .push(section)?
                    .build())
            }
            "access_control" => {
                let node = text_node(
                    "security_access_control",
                    "Access Control",
                    json!("unavailable: no general RBAC backend is installed"),
                )?;
                let section =
                    section_node("security_access_section", "Access Control", vec![node])?;
                Ok(ViewBuilder::new("Security > Access Control")
                    .push(section)?
                    .build())
            }
            other => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown security page `{other}`"),
            )),
        }
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "security.firewall" => {
                let rules = self.backend.read_rules()?.unwrap_or_default();
                let valid = Self::validate_rules(&rules).is_ok();
                Ok(InvokeResult::query(json!({
                    "rules": rules,
                    "valid": valid,
                    "access_control": "unavailable"
                })))
            }
            "security.rules" => {
                let rules = arguments
                    .get("rules")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Validation, "rules is required")
                    })?;
                Self::validate_rules(rules)?;
                *draft = json!({"rules": rules});
                Ok(InvokeResult::mutation("draft"))
            }
            "security.rbac" | "security.access" => Err(ProtocolError::new(
                ErrorCode::Unsupported,
                "general RBAC administration is not available",
            )),
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown security capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let mut errors = Vec::new();
        let valid = match draft.get("rules").and_then(Value::as_str) {
            Some(rules) => match Self::validate_rules(rules) {
                Ok(()) => true,
                Err(error) => {
                    errors.push(ValidationIssue {
                        path: Some("rules".to_owned()),
                        code: Some("invalid_rules".to_owned()),
                        message: error.message,
                    });
                    false
                }
            },
            None => {
                errors.push(ValidationIssue {
                    path: Some("rules".to_owned()),
                    code: Some("required".to_owned()),
                    message: "rules is required".to_owned(),
                });
                false
            }
        };
        Ok(ValidationResult {
            valid,
            errors,
            warnings: vec![ValidationIssue {
                path: None,
                code: Some("unsupported".to_owned()),
                message: "access control/RBAC is unavailable".to_owned(),
            }],
            draft_revision: "draft".to_owned(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let before = base.persistent.get("rules").cloned();
        let after = draft.get("rules").cloned();
        if before == after {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: vec!["access control/RBAC is unavailable".to_owned()],
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        }
        let rules = draft
            .get("rules")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "rules is required"))?;
        Self::validate_rules(rules)?;
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: "firewall.rules".to_owned(),
                action: "set".to_owned(),
                field: Some("rules".to_owned()),
                before,
                after: Some(json!(rules)),
                sensitive: false,
            }],
            steps: vec![PlanStep {
                step_id: "security.rules".to_owned(),
                owner: "raven-module-security".to_owned(),
                target: "firewall.rules".to_owned(),
                action: "set".to_owned(),
                field: Some("rules".to_owned()),
                before: base.persistent.get("rules").cloned(),
                after: Some(json!(rules)),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["file:/etc/pf.conf".to_owned()],
                depends_on: Vec::new(),
            }],
            targets: vec!["firewall.rules".to_owned()],
            warnings: vec!["access control/RBAC is unavailable".to_owned()],
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        Ok(json!({"rules": self.backend.read_rules()?}))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let rules = Self::draft_rules(draft)?;
        self.backend.write_rules(Some(&rules))?;
        let after = self.backend.read_rules()?;
        if after.as_deref() != Some(rules.as_str()) {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "firewall rules verification failed after apply",
            ));
        }
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        match prepared.get("rules") {
            Some(Value::String(rules)) => self.backend.write_rules(Some(rules)),
            Some(Value::Null) => self.backend.write_rules(None),
            _ => Err(ProtocolError::new(
                ErrorCode::Rollback,
                "missing firewall rules snapshot",
            )),
        }
    }
}

fn revision_for(rules: &str) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in rules.as_bytes() {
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
