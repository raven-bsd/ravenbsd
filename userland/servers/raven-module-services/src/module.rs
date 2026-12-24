// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native service listing, status and lifecycle over svcd's `svc:` scheme plus the
//! persistent service enable set in `/etc/raven/services.enable`.

use std::path::{Path, PathBuf};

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

/// Supported service actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceAction {
    /// Start the service.
    Start,
    /// Stop the service.
    Stop,
    /// Restart the service.
    Restart,
    /// Persistently enable the service.
    Enable,
    /// Persistently disable the service.
    Disable,
}

impl ServiceAction {
    fn parse(value: &str) -> Result<Self, ProtocolError> {
        match value {
            "start" => Ok(Self::Start),
            "stop" => Ok(Self::Stop),
            "restart" => Ok(Self::Restart),
            "enable" => Ok(Self::Enable),
            "disable" => Ok(Self::Disable),
            other => Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown service action `{other}`"),
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Enable => "enable",
            Self::Disable => "disable",
        }
    }
}

/// Observed service configuration and runtime state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceInfo {
    /// Service name from `/etc/services.d` or `svc:`.
    pub name: String,
    /// Whether a manifest exists.
    pub configured: bool,
    /// Whether the service is enabled in `/etc/raven/services.enable`.
    pub enabled: bool,
    /// Manifest executable path.
    pub exec: Option<String>,
    /// Manifest arguments.
    pub args: Vec<String>,
    /// Runtime state (`running`, `stopped`, `starting`, `restarting`, `failed`, `gave_up`,
    /// or `unavailable` when no live svc: authority exists).
    pub state: String,
    /// Runtime handle/pid, when reported.
    pub handle: Option<u64>,
    /// Restart count since the last window reset.
    pub restarts: u32,
    /// Runtime generation, when reported.
    pub generation: Option<u64>,
}

impl ServiceInfo {
    fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({"name": self.name}))
    }
}

/// Services backend contract.
pub trait ServicesBackend: Send {
    /// List manifest-configured and runtime services.
    fn list(&self) -> Result<Vec<ServiceInfo>, ProtocolError>;
    /// Look up one service.
    fn status(&self, name: &str) -> Result<ServiceInfo, ProtocolError> {
        self.list()?
            .into_iter()
            .find(|service| service.name == name)
            .ok_or_else(|| {
                ProtocolError::new(ErrorCode::Validation, format!("unknown service `{name}`"))
            })
    }
    /// Perform one lifecycle or persistent enable action.
    fn control(&mut self, name: &str, action: ServiceAction) -> Result<(), ProtocolError>;
    /// Capture a compensation snapshot.
    fn snapshot(&self) -> Result<Value, ProtocolError>;
    /// Restore a compensation snapshot.
    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError>;
}

/// Production backend backed by `/etc/services.d`, `/etc/raven/services.enable` and (on
/// RavenBSD) the `svc:` scheme served by PID 1 `svcd`.
#[derive(Clone, Debug)]
pub struct LiveServicesBackend {
    root: PathBuf,
}

impl LiveServicesBackend {
    /// Production backend rooted at `/`.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
        }
    }

    /// Backend rooted at `root` for images and tests.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn enable_file(&self) -> PathBuf {
        self.root.join("etc/raven/services.enable")
    }
}

impl Default for LiveServicesBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl ServicesBackend for LiveServicesBackend {
    fn list(&self) -> Result<Vec<ServiceInfo>, ProtocolError> {
        let manifests = raven_config::load_service_state(&self.root).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot load services: {error}"),
            )
        })?;
        let runtime = runtime_services()?;
        let mut services = Vec::new();
        for manifest_service in &manifests.manifests {
            let runtime_info = runtime
                .iter()
                .find(|service| service.name == manifest_service.name);
            services.push(ServiceInfo {
                name: manifest_service.name.clone(),
                configured: true,
                enabled: manifest_service.enable,
                exec: Some(manifest_service.exec.clone()),
                args: manifest_service.args.clone(),
                state: runtime_info
                    .map(|service| service.state.clone())
                    .unwrap_or_else(|| runtime_unavailable_state().to_owned()),
                handle: runtime_info.and_then(|service| service.handle),
                restarts: runtime_info.map(|service| service.restarts).unwrap_or(0),
                generation: runtime_info.and_then(|service| service.generation),
            });
        }
        for runtime_info in runtime {
            if !services
                .iter()
                .any(|service| service.name == runtime_info.name)
            {
                services.push(runtime_info);
            }
        }
        services.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(services)
    }

    fn control(&mut self, name: &str, action: ServiceAction) -> Result<(), ProtocolError> {
        // Validate existence before any mutation (and before an empty enable file write).
        let known = raven_config::load_service_state(&self.root)
            .map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("cannot load services: {error}"),
                )
            })?
            .manifests
            .iter()
            .any(|manifest| manifest.name == name);
        if !known {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown service `{name}`"),
            ));
        }
        match action {
            ServiceAction::Enable | ServiceAction::Disable => {
                raven_config::set_enabled(&self.root, name, action == ServiceAction::Enable)
                    .map(|_| ())
                    .map_err(|error| {
                        ProtocolError::new(
                            ErrorCode::Apply,
                            format!("cannot update service `{name}` enable state: {error}"),
                        )
                    })
            }
            ServiceAction::Start | ServiceAction::Stop | ServiceAction::Restart => {
                control_runtime(name, action)
            }
        }
    }

    fn snapshot(&self) -> Result<Value, ProtocolError> {
        let enable = match std::fs::read_to_string(self.enable_file()) {
            Ok(text) => Value::String(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Null,
            Err(error) => {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("cannot snapshot services enable file: {error}"),
                ));
            }
        };
        let services = self.list()?;
        Ok(json!({
            "enable": enable,
            "services": services.iter().map(|service| json!({
                "name": service.name,
                "state": service.state
            })).collect::<Vec<_>>(),
        }))
    }

    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError> {
        if let Some(enable) = snapshot.get("enable") {
            let path = self.enable_file();
            match enable {
                Value::String(text) => {
                    write_atomic(&path, text)?;
                }
                Value::Null => match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(ProtocolError::new(
                            ErrorCode::Rollback,
                            format!("cannot remove services enable file: {error}"),
                        ));
                    }
                },
                _ => {
                    return Err(ProtocolError::new(
                        ErrorCode::Rollback,
                        "invalid services enable snapshot",
                    ));
                }
            }
        }
        if let Some(expected) = snapshot.get("services").and_then(Value::as_array) {
            for entry in expected {
                let Some(name) = entry.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let Some(state) = entry.get("state").and_then(Value::as_str) else {
                    continue;
                };
                let current = self
                    .status(name)
                    .map(|service| service.state)
                    .unwrap_or_default();
                let want_running = matches!(state, "running" | "starting");
                let is_running = matches!(current.as_str(), "running" | "starting" | "restarting");
                if want_running && !is_running {
                    let _ = control_runtime(name, ServiceAction::Start);
                } else if !want_running && is_running {
                    let _ = control_runtime(name, ServiceAction::Stop);
                }
            }
        }
        Ok(())
    }
}

fn write_atomic(path: &Path, text: &str) -> Result<(), ProtocolError> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Rollback,
                format!("cannot create {}: {error}", parent.display()),
            )
        })?;
    }
    let temp = path.with_file_name(format!(".services.enable.{}.tmp", std::process::id()));
    let result = (|| -> Result<(), ProtocolError> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp)
            .map_err(|error| {
                ProtocolError::new(ErrorCode::Rollback, format!("enable temp: {error}"))
            })?;
        file.write_all(text.as_bytes()).map_err(|error| {
            ProtocolError::new(ErrorCode::Rollback, format!("enable write: {error}"))
        })?;
        file.sync_all().map_err(|error| {
            ProtocolError::new(ErrorCode::Rollback, format!("enable sync: {error}"))
        })?;
        drop(file);
        std::fs::rename(&temp, path).map_err(|error| {
            ProtocolError::new(ErrorCode::Rollback, format!("enable rename: {error}"))
        })?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(target_os = "ravenbsd")]
const fn runtime_unavailable_state() -> &'static str {
    "unavailable"
}

#[cfg(not(target_os = "ravenbsd"))]
const fn runtime_unavailable_state() -> &'static str {
    "unavailable"
}

#[cfg(not(target_os = "ravenbsd"))]
fn runtime_services() -> Result<Vec<ServiceInfo>, ProtocolError> {
    Ok(Vec::new())
}

#[cfg(not(target_os = "ravenbsd"))]
fn control_runtime(name: &str, _action: ServiceAction) -> Result<(), ProtocolError> {
    Err(ProtocolError::new(
        ErrorCode::Unsupported,
        format!("live lifecycle control for `{name}` requires the RavenBSD svc: scheme"),
    ))
}

#[cfg(target_os = "ravenbsd")]
fn runtime_services() -> Result<Vec<ServiceInfo>, ProtocolError> {
    use raven_proto_fs::{DirEntryIter, WIRE_OPEN_READ};
    use raven_scheme::Client;

    let client = Client::new();
    let handle = client
        .open("svc:", u32::from(WIRE_OPEN_READ))
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("svc: directory: {}", error.description()),
            )
        })?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = client.read(handle, 0, &mut buffer).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("svc: directory: {}", error.description()),
            )
        })?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(buffer.get(..read).unwrap_or_default());
    }
    let _ = client.close(handle);
    let mut services = Vec::new();
    for entry in DirEntryIter::new(&data) {
        let entry = entry.map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("svc: directory entry: {error}"),
            )
        })?;
        let name = String::from_utf8(entry.name.to_vec()).map_err(|_| {
            ProtocolError::new(ErrorCode::Unavailable, "svc: entry name is not UTF-8")
        })?;
        if let Ok(info) = read_runtime_status(&client, &name) {
            services.push(info);
        }
    }
    Ok(services)
}

#[cfg(target_os = "ravenbsd")]
fn read_runtime_status(
    client: &raven_scheme::Client,
    name: &str,
) -> Result<ServiceInfo, ProtocolError> {
    use raven_proto_fs::WIRE_OPEN_READ;
    use raven_proto_svc::Status;

    let path = format!("svc:/{name}");
    let handle = client
        .open(&path, u32::from(WIRE_OPEN_READ))
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("{path}: {}", error.description()),
            )
        })?;
    let mut buffer = [0u8; 128];
    let read = client.read(handle, 0, &mut buffer).map_err(|error| {
        ProtocolError::new(
            ErrorCode::Unavailable,
            format!("{path}: {}", error.description()),
        )
    })?;
    let _ = client.close(handle);
    let status = Status::decode(buffer.get(..read).unwrap_or_default()).map_err(|_| {
        ProtocolError::new(
            ErrorCode::Unavailable,
            format!("{path}: malformed status line"),
        )
    })?;
    let generation = read_runtime_generation(client, name);
    Ok(ServiceInfo {
        name: status.name.to_owned(),
        configured: false,
        enabled: false,
        exec: None,
        args: Vec::new(),
        state: status.state.as_str().to_owned(),
        handle: Some(u64::from(status.handle)),
        restarts: status.restarts,
        generation,
    })
}

#[cfg(target_os = "ravenbsd")]
fn read_runtime_generation(client: &raven_scheme::Client, name: &str) -> Option<u64> {
    use raven_proto_fs::WIRE_OPEN_READ;
    let path = format!("svc:/{name}.gen");
    let handle = client.open(&path, u32::from(WIRE_OPEN_READ)).ok()?;
    let mut buffer = [0u8; 32];
    let read = client.read(handle, 0, &mut buffer).ok()?;
    let _ = client.close(handle);
    std::str::from_utf8(buffer.get(..read)?)
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[cfg(target_os = "ravenbsd")]
fn control_runtime(name: &str, action: ServiceAction) -> Result<(), ProtocolError> {
    use raven_proto_fs::WIRE_OPEN_READ;
    use raven_proto_svc::Op;
    use raven_scheme::Client;

    let op = match action {
        ServiceAction::Start => Op::Start,
        ServiceAction::Stop => Op::Stop,
        ServiceAction::Restart => Op::Restart,
        ServiceAction::Enable | ServiceAction::Disable => unreachable!("persistent action"),
    };
    let client = Client::new();
    let path = format!("svc:/{name}");
    let handle = client
        .open(&path, u32::from(WIRE_OPEN_READ))
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("{path}: {}", error.description()),
            )
        })?;
    let mut response = [0u8; 1];
    let result = client.call(handle, &[op.as_u8()], &mut response);
    let _ = client.close(handle);
    result.map_err(|error| {
        ProtocolError::new(
            ErrorCode::Apply,
            format!("svc:/{name} {}: {}", action.as_str(), error.description()),
        )
    })?;
    // Wait for a bounded number of 10 ms intervals for the supervisor to reach a terminal state.
    for _ in 0..200 {
        let info = read_runtime_status(&client, name)?;
        let done = match action {
            ServiceAction::Start | ServiceAction::Restart => info.state == "running",
            ServiceAction::Stop => info.state == "stopped",
            ServiceAction::Enable | ServiceAction::Disable => true,
        };
        if done {
            return Ok(());
        }
        if matches!(info.state.as_str(), "failed" | "gave_up") {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                format!("service `{name}` ended in state `{}`", info.state),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err(ProtocolError::new(
        ErrorCode::Operation,
        format!(
            "service `{name}` did not reach terminal state after {}",
            action.as_str()
        ),
    ))
}

/// Services module implementation.
pub struct ServicesModule {
    backend: Box<dyn ServicesBackend>,
}

impl ServicesModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl ServicesBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveServicesBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let list = CapabilityDescriptor {
            id: "services.list".to_owned(),
            kind: CapabilityKind::Query,
            summary: "List services, enable state and runtime status".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let status = CapabilityDescriptor {
            id: "services.status".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show one service's enable state and runtime status".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"],
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let action = CapabilityDescriptor {
            id: "services.action".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Start, stop, restart, enable or disable a service".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "action": {
                        "type": "string",
                        "enum": ["start", "stop", "restart", "enable", "disable"]
                    }
                },
                "required": ["name", "action"],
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
            .page("services", "Services", 10)?
            .capability(list)?
            .capability(status)?
            .capability(action)
            .map(|builder| builder.build())
    }

    fn persistent_from_services(services: &[ServiceInfo]) -> Value {
        json!({
            "services": services.iter().map(ServiceInfo::to_value).collect::<Vec<_>>(),
            "action": null
        })
    }

    fn parse_action(arguments: &Value) -> Result<(String, ServiceAction), ProtocolError> {
        let object = arguments.as_object().ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Validation,
                "service action arguments must be an object",
            )
        })?;
        for key in object.keys() {
            if !matches!(key.as_str(), "name" | "action") {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    format!("unknown service action field `{key}`"),
                ));
            }
        }
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?
            .to_owned();
        if !raven_proto_svc::valid_name(&name) {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("invalid service name `{name}`"),
            ));
        }
        let action = object
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "action is required"))?;
        Ok((name, ServiceAction::parse(action)?))
    }

    fn draft_action(draft: &Value) -> Option<&Value> {
        draft.get("action").filter(|value| !value.is_null())
    }

    fn service_before(&self, action: &Value) -> Result<Option<ServiceInfo>, ProtocolError> {
        let (name, _) = Self::parse_action(action)?;
        Ok(self
            .backend
            .list()?
            .into_iter()
            .find(|service| service.name == name))
    }
}

impl SetupModule for ServicesModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let services = self.backend.list()?;
        let persistent = Self::persistent_from_services(&services);
        Ok(ProbeResult {
            class: "services".to_owned(),
            revision: revision_for(&persistent),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed: persistent.clone(),
            running: persistent.clone(),
            persistent,
            differences: Vec::new(),
            updated_at: timestamp(),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        if page != "services" {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown services page `{page}`"),
            ));
        }
        let services = self.backend.list()?;
        let mut children = Vec::new();
        for (index, service) in services.iter().enumerate() {
            let mut node = text_node(
                format!("service_{index}"),
                service.name.clone(),
                json!(format!(
                    "state={} enabled={} restarts={} exec={}",
                    service.state,
                    service.enabled,
                    service.restarts,
                    service.exec.as_deref().unwrap_or("-")
                )),
            )?;
            node.extensions.insert(
                BINDING_EXTENSION.to_owned(),
                json!({
                    "capability": "services.action",
                    "arguments": {"name": service.name, "action": "restart"}
                }),
            );
            children.push(node);
        }
        let action_args = Self::draft_action(draft).cloned();
        children.push(action_node(
            "services_apply_action",
            "Apply service action",
            "services.action",
            action_args,
        )?);
        let section = section_node("services_section", "Services", children)?;
        Ok(ViewBuilder::new("System > Services").push(section)?.build())
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "services.list" => Ok(InvokeResult::query(json!({
                "services": self
                    .backend
                    .list()?
                    .iter()
                    .map(ServiceInfo::to_value)
                    .collect::<Vec<_>>()
            }))),
            "services.status" => {
                let name = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?;
                Ok(InvokeResult::query(self.backend.status(name)?.to_value()))
            }
            "services.action" => {
                let (name, action) = Self::parse_action(arguments)?;
                self.backend
                    .list()?
                    .iter()
                    .find(|service| service.name == name)
                    .ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            format!("unknown service `{name}`"),
                        )
                    })?;
                if !draft.is_object() || draft.get("services").is_none() {
                    *draft = Self::persistent_from_services(&self.backend.list()?);
                }
                if let Some(object) = draft.as_object_mut() {
                    object.insert(
                        "action".to_owned(),
                        json!({"name": name, "action": action.as_str()}),
                    );
                }
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown services capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let Some(action_value) = Self::draft_action(draft) else {
            return Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            });
        };
        let result = Self::parse_action(action_value).and_then(|(name, _)| {
            self.backend.list().and_then(|services| {
                if services.iter().any(|service| service.name == name) {
                    Ok(())
                } else {
                    Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("unknown service `{name}`"),
                    ))
                }
            })
        });
        Ok(match result {
            Ok(()) => ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            },
            Err(error) => ValidationResult {
                valid: false,
                errors: vec![ValidationIssue {
                    path: Some("action".to_owned()),
                    code: Some("invalid".to_owned()),
                    message: error.message,
                }],
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            },
        })
    }

    fn plan(&self, _base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let Some(action_value) = Self::draft_action(draft) else {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        };
        let (name, action) = Self::parse_action(action_value)?;
        let before = self.service_before(action_value)?;
        if before.is_none() {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown service `{name}`"),
            ));
        }
        let before_value = before.as_ref().map(ServiceInfo::to_value);
        let after = match action {
            ServiceAction::Enable => json!({"name": name, "enabled": true}),
            ServiceAction::Disable => json!({"name": name, "enabled": false}),
            ServiceAction::Start | ServiceAction::Restart => {
                json!({"name": name, "state": "running"})
            }
            ServiceAction::Stop => json!({"name": name, "state": "stopped"}),
        };
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: format!("services.{name}"),
                action: action.as_str().to_owned(),
                field: Some("service".to_owned()),
                before: before_value,
                after: Some(after.clone()),
                sensitive: false,
            }],
            steps: vec![PlanStep {
                step_id: format!("services.{name}.{}", action.as_str()),
                owner: "raven-module-services".to_owned(),
                target: format!("services.{name}"),
                action: action.as_str().to_owned(),
                field: Some("service".to_owned()),
                before: before.as_ref().map(ServiceInfo::to_value),
                after: Some(after),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec![format!("service:{name}")],
                depends_on: Vec::new(),
            }],
            targets: vec![format!("services.{name}")],
            warnings: vec![
                "service lifecycle actions wait synchronously for a terminal state; long-running progress is visible through svc: status".to_owned(),
            ],
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        self.backend.snapshot()
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let Some(action_value) = Self::draft_action(draft) else {
            return Ok(ModuleApplied {
                applied: true,
                message: None,
            });
        };
        let (name, action) = Self::parse_action(action_value)?;
        self.backend.control(&name, action)?;
        if let Ok(service) = self.backend.status(&name) {
            let ok = match action {
                ServiceAction::Enable => service.enabled,
                ServiceAction::Disable => !service.enabled,
                ServiceAction::Start | ServiceAction::Restart => {
                    service.state == "running" || service.state == "unavailable"
                }
                ServiceAction::Stop => service.state == "stopped" || service.state == "unavailable",
            };
            if !ok {
                return Err(ProtocolError::new(
                    ErrorCode::Apply,
                    format!(
                        "service `{name}` verification failed after {}: state={} enabled={}",
                        action.as_str(),
                        service.state,
                        service.enabled
                    ),
                ));
            }
        }
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.backend.restore(prepared)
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
