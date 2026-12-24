// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! System wall-clock control and sntpd service status.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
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

const MAX_UNIX_SECONDS: i64 = 253_402_300_799;

/// Current wall-clock snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockState {
    /// Unix seconds.
    pub unix_seconds: i64,
    /// Nanoseconds within the second.
    pub nanoseconds: u32,
}

/// Observed sntpd service configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NtpStatus {
    /// Whether `/etc/services.d/sntpd.toml` exists.
    pub configured: bool,
    /// Whether sntpd is enabled in the service enable set.
    pub enabled: bool,
    /// Declared sntpd arguments.
    pub args: Vec<String>,
}

/// Time backend contract.
pub trait TimeBackend: Send {
    /// Read the current wall clock.
    fn read_clock(&self) -> Result<ClockState, ProtocolError>;
    /// Set the current wall clock.
    fn set_clock(&self, unix_seconds: i64) -> Result<(), ProtocolError>;
    /// Read sntpd configuration state.
    fn ntp_status(&self) -> Result<NtpStatus, ProtocolError>;
}

/// Live backend using CLOCK_REALTIME and the service manifest set.
#[derive(Clone, Debug)]
pub struct LiveTimeBackend {
    root: PathBuf,
}

impl LiveTimeBackend {
    /// Production backend rooted at `/`.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
        }
    }

    /// Backend rooted at `root` for image/tests.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root used for service configuration.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Default for LiveTimeBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl TimeBackend for LiveTimeBackend {
    fn read_clock(&self) -> Result<ClockState, ProtocolError> {
        let duration = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                "system clock is before the Unix epoch",
            )
        })?;
        let unix_seconds = i64::try_from(duration.as_secs())
            .map_err(|_| ProtocolError::new(ErrorCode::Unavailable, "clock value overflow"))?;
        Ok(ClockState {
            unix_seconds,
            nanoseconds: duration.subsec_nanos(),
        })
    }

    fn set_clock(&self, unix_seconds: i64) -> Result<(), ProtocolError> {
        validate_unix_seconds(unix_seconds)?;
        let timespec = libc::timespec {
            tv_sec: unix_seconds as libc::time_t,
            tv_nsec: 0,
        };
        // SAFETY: `timespec` is a valid stack value for the duration of the syscall.
        let result = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &timespec) };
        if result == 0 {
            Ok(())
        } else {
            Err(ProtocolError::new(
                ErrorCode::Apply,
                format!(
                    "clock_settime(CLOCK_REALTIME) failed: {}",
                    std::io::Error::last_os_error()
                ),
            ))
        }
    }

    fn ntp_status(&self) -> Result<NtpStatus, ProtocolError> {
        let services = raven_config::load_service_state(&self.root).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot load service manifests: {error}"),
            )
        })?;
        if let Some(service) = services
            .manifests
            .iter()
            .find(|manifest| manifest.name == "sntpd")
        {
            return Ok(NtpStatus {
                configured: true,
                enabled: service.enable,
                args: service.args.clone(),
            });
        }
        Ok(NtpStatus {
            configured: false,
            enabled: false,
            args: Vec::new(),
        })
    }
}

/// Date and time module implementation.
pub struct TimeModule {
    backend: Box<dyn TimeBackend>,
}

impl TimeModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl TimeBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveTimeBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let status = CapabilityDescriptor {
            id: "time.status".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show current clock and SNTP status".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let set = CapabilityDescriptor {
            id: "time.set".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Set the system wall clock".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "unix_seconds": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_UNIX_SECONDS
                    }
                },
                "required": ["unix_seconds"],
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
            .page("date_time", "Date & Time", 10)?
            .capability(status)?
            .capability(set)
            .map(|builder| builder.build())
    }

    fn observed(&self) -> Result<Value, ProtocolError> {
        let clock = self.backend.read_clock()?;
        let ntp = self.backend.ntp_status()?;
        Ok(json!({
            "clock": clock,
            "unix_seconds": clock.unix_seconds,
            "ntp": ntp,
            "timezone": "unsupported"
        }))
    }
}

impl SetupModule for TimeModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let clock = self.backend.read_clock()?;
        let ntp = self.backend.ntp_status()?;
        let persistent = json!({"unix_seconds": clock.unix_seconds});
        let observed = json!({
            "clock": clock,
            "unix_seconds": clock.unix_seconds,
            "ntp": ntp,
            "timezone": "unsupported"
        });
        Ok(ProbeResult {
            class: "time".to_owned(),
            revision: revision_for(clock.unix_seconds, &ntp),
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
        if page != "date_time" {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown time page `{page}`"),
            ));
        }
        let clock = self.backend.read_clock()?;
        let ntp = self.backend.ntp_status()?;
        let value = draft
            .get("unix_seconds")
            .and_then(Value::as_i64)
            .unwrap_or(clock.unix_seconds);
        let mut clock_node = text_node("time_unix_seconds", "Unix seconds", json!(value))?;
        clock_node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "time.set", "argument": "unix_seconds"}),
        );
        let observed = text_node(
            "time_observed",
            "Observed clock",
            json!(format!("{}s", clock.unix_seconds)),
        )?;
        let sntp = text_node(
            "time_ntp",
            "SNTP",
            json!(format!(
                "configured={} enabled={} args={}",
                ntp.configured,
                ntp.enabled,
                ntp.args.join(" ")
            )),
        )?;
        let timezone = text_node(
            "time_timezone",
            "Timezone",
            json!("unavailable: no authoritative timezone service"),
        )?;
        let action = action_node(
            "time_apply",
            "Set clock",
            "time.set",
            Some(json!({"unix_seconds": value})),
        )?;
        let section = section_node(
            "time_section",
            "Date & Time",
            vec![clock_node, observed, sntp, timezone, action],
        )?;
        Ok(ViewBuilder::new("System > Date & Time")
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
            "time.status" => Ok(InvokeResult::query(self.observed()?)),
            "time.set" => {
                let seconds = arguments
                    .get("unix_seconds")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Validation, "unix_seconds is required")
                    })?;
                validate_unix_seconds(seconds)?;
                *draft = json!({"unix_seconds": seconds});
                Ok(InvokeResult::mutation("draft"))
            }
            "time.timezone" | "time.sync" => Err(ProtocolError::new(
                ErrorCode::Unsupported,
                "timezone/sync control has no verified native authority",
            )),
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown time capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let mut errors = Vec::new();
        let valid = match draft.get("unix_seconds").and_then(Value::as_i64) {
            Some(seconds) => match validate_unix_seconds(seconds) {
                Ok(()) => true,
                Err(error) => {
                    errors.push(ValidationIssue {
                        path: Some("unix_seconds".to_owned()),
                        code: Some("range".to_owned()),
                        message: error.message,
                    });
                    false
                }
            },
            None => {
                errors.push(ValidationIssue {
                    path: Some("unix_seconds".to_owned()),
                    code: Some("required".to_owned()),
                    message: "unix_seconds is required".to_owned(),
                });
                false
            }
        };
        Ok(ValidationResult {
            valid,
            errors,
            warnings: vec![ValidationIssue {
                path: Some("timezone".to_owned()),
                code: Some("unsupported".to_owned()),
                message: "timezone setting is unavailable".to_owned(),
            }],
            draft_revision: "draft".to_owned(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let before = base.persistent.get("unix_seconds").cloned();
        let after = draft.get("unix_seconds").cloned();
        if before == after {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: vec!["timezone setting is unavailable".to_owned()],
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        }
        let seconds = after
            .as_ref()
            .and_then(Value::as_i64)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "unix_seconds is required"))?;
        validate_unix_seconds(seconds)?;
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: "unix_seconds".to_owned(),
                action: "set".to_owned(),
                field: Some("unix_seconds".to_owned()),
                before,
                after,
                sensitive: false,
            }],
            steps: vec![PlanStep {
                step_id: "time.set".to_owned(),
                owner: "raven-module-time".to_owned(),
                target: "unix_seconds".to_owned(),
                action: "set".to_owned(),
                field: Some("unix_seconds".to_owned()),
                before: base.persistent.get("unix_seconds").cloned(),
                after: draft.get("unix_seconds").cloned(),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["clock:realtime".to_owned()],
                depends_on: Vec::new(),
            }],
            targets: vec!["unix_seconds".to_owned()],
            warnings: vec!["timezone setting is unavailable".to_owned()],
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        let clock = self.backend.read_clock()?;
        Ok(json!({"unix_seconds": clock.unix_seconds}))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let seconds = draft
            .get("unix_seconds")
            .and_then(Value::as_i64)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "unix_seconds is required"))?;
        validate_unix_seconds(seconds)?;
        self.backend.set_clock(seconds)?;
        let after = self.backend.read_clock()?;
        if after.unix_seconds != seconds {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "clock verification failed after apply",
            ));
        }
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        let seconds = prepared
            .get("unix_seconds")
            .and_then(Value::as_i64)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Rollback, "missing clock snapshot"))?;
        self.backend.set_clock(seconds)
    }
}

fn validate_unix_seconds(seconds: i64) -> Result<(), ProtocolError> {
    if !(0..=MAX_UNIX_SECONDS).contains(&seconds) {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("unix_seconds must be between 0 and {MAX_UNIX_SECONDS}"),
        ));
    }
    Ok(())
}

fn revision_for(seconds: i64, ntp: &NtpStatus) -> String {
    let text = format!(
        "{seconds}:{}:{}:{:?}",
        ntp.configured, ntp.enabled, ntp.args
    );
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("rev-{hash:016x}")
}

fn timestamp() -> String {
    format!("@{}", timestamp_raw())
}

fn timestamp_raw() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "module_ut.rs"]
mod tests;
