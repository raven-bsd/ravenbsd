// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native service listing, status and lifecycle over svcd's `svc:` scheme plus the
//! persistent service enable set in `/etc/raven/services.enable`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{
    BINDING_EXTENSION, EPHEMERAL_EXTENSION, IMMEDIATE_ACTION_EXTENSION, OPTIONS_EXTENSION,
    RESULT_FORMAT_EXTENSION, SELECTION_EXTENSION, SPACING_EXTENSION, TONE_EXTENSION, action_node,
    section_node, view_node,
};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNode, ViewNodeKind,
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
    /// Required Markdown service description from the manifest.
    #[serde(default)]
    pub description: String,
    /// Whether a manifest exists.
    pub configured: bool,
    /// Whether the service is enabled in `/etc/raven/services.enable`.
    pub enabled: bool,
    /// Whether the manifest marks the service as required for boot.
    #[serde(default)]
    pub required: bool,
    /// Manifest executable path.
    pub exec: Option<String>,
    /// Manifest arguments.
    pub args: Vec<String>,
    /// Dependencies declared by the manifest.
    #[serde(default)]
    pub needs: Vec<String>,
    /// Schemes/services provided by the manifest.
    #[serde(default)]
    pub provides: Vec<String>,
    /// Restart policy name.
    #[serde(default)]
    pub restart_policy: String,
    /// Maximum restart attempts.
    #[serde(default)]
    pub max_restarts: u32,
    /// Restart delay in milliseconds.
    #[serde(default)]
    pub restart_delay_ms: u32,
    /// Readiness policy name.
    #[serde(default)]
    pub readiness: String,
    /// Readiness timeout in milliseconds.
    #[serde(default)]
    pub ready_timeout_ms: u32,
    /// Grants declared by the manifest.
    #[serde(default)]
    pub grants: Vec<String>,
    /// Environment variable names declared by the manifest (values are not displayed).
    #[serde(default)]
    pub env_keys: Vec<String>,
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
    #[cfg_attr(not(target_os = "ravenbsd"), allow(dead_code))]
    fn runtime_only(
        name: String,
        state: String,
        handle: Option<u64>,
        restarts: u32,
        generation: Option<u64>,
    ) -> Self {
        Self {
            name,
            description: String::new(),
            configured: false,
            enabled: false,
            required: false,
            exec: None,
            args: Vec::new(),
            needs: Vec::new(),
            provides: Vec::new(),
            restart_policy: String::new(),
            max_restarts: 0,
            restart_delay_ms: 0,
            readiness: String::new(),
            ready_timeout_ms: 0,
            grants: Vec::new(),
            env_keys: Vec::new(),
            state,
            handle,
            restarts,
            generation,
        }
    }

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
                description: manifest_service.description.clone(),
                configured: true,
                enabled: manifest_service.enable,
                required: manifest_service.required,
                exec: Some(manifest_service.exec.clone()),
                args: manifest_service.args.clone(),
                needs: manifest_service.needs.clone(),
                provides: manifest_service.provides.clone(),
                restart_policy: restart_name(manifest_service.restart).to_owned(),
                max_restarts: manifest_service.max_restarts,
                restart_delay_ms: manifest_service.restart_delay_ms,
                readiness: readiness_name(manifest_service.readiness).to_owned(),
                ready_timeout_ms: manifest_service.ready_timeout_ms,
                grants: manifest_service.grants.clone(),
                env_keys: manifest_service
                    .env
                    .iter()
                    .map(|(key, _)| key.clone())
                    .collect(),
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
    Ok(ServiceInfo::runtime_only(
        status.name.to_owned(),
        status.state.as_str().to_owned(),
        Some(u64::from(status.handle)),
        status.restarts,
        generation,
    ))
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

/// Presentation-only selection/filter state remembered across probe refreshes.
#[derive(Clone, Debug, Default)]
struct UiState {
    selected: Option<String>,
    filter: String,
}

/// Services module implementation.
pub struct ServicesModule {
    backend: Box<dyn ServicesBackend>,
    ui: Mutex<UiState>,
}

impl ServicesModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl ServicesBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
            ui: Mutex::new(UiState {
                selected: None,
                filter: "all".to_owned(),
            }),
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
        let describe = CapabilityDescriptor {
            id: "services.describe".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show the Markdown description and dependencies of a service".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let select = CapabilityDescriptor {
            id: "services.select".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Select the service shown in the management view".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"],
                "additionalProperties": false
            }),
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        };
        let filter = CapabilityDescriptor {
            id: "services.filter".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Filter the service list by state".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "filter": {
                        "type": "string",
                        "enum": ["all", "running", "stopped", "enabled", "disabled"]
                    }
                },
                "required": ["filter"],
                "additionalProperties": false
            }),
            semantics: Some(TransactionSemantics::Compensating),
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
                "required": ["action"],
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
            .capability(describe)?
            .capability(select)?
            .capability(filter)?
            .capability(action)
            .map(|builder| builder.build())
    }

    fn persistent_from_services(
        services: &[ServiceInfo],
        selected: Option<&str>,
        filter: &str,
    ) -> Value {
        json!({
            "services": services.iter().map(ServiceInfo::to_value).collect::<Vec<_>>(),
            "selected": selected,
            "filter": filter,
            "action": null
        })
    }

    fn default_selected(services: &[ServiceInfo]) -> Option<String> {
        services.first().map(|service| service.name.clone())
    }

    fn remembered_filter(ui: &UiState) -> &'static str {
        match ui.filter.as_str() {
            "running" => "running",
            "stopped" => "stopped",
            "enabled" => "enabled",
            "disabled" => "disabled",
            _ => "all",
        }
    }

    fn remembered_selected(ui: &UiState, services: &[ServiceInfo]) -> Option<String> {
        ui.selected
            .as_deref()
            .filter(|name| services.iter().any(|service| service.name == *name))
            .map(str::to_owned)
            .or_else(|| Self::default_selected(services))
    }

    fn update_ui(&self, selected: Option<String>, filter: Option<&str>) {
        if let Ok(mut ui) = self.ui.lock() {
            if let Some(selected) = selected {
                ui.selected = Some(selected);
            }
            if let Some(filter) = filter {
                ui.filter = filter.to_owned();
            }
        }
    }

    fn parse_filter(value: &str) -> Result<&'static str, ProtocolError> {
        match value {
            "all" => Ok("all"),
            "running" => Ok("running"),
            "stopped" => Ok("stopped"),
            "enabled" => Ok("enabled"),
            "disabled" => Ok("disabled"),
            other => Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown service filter `{other}`"),
            )),
        }
    }

    fn parse_action(
        arguments: &Value,
        draft: Option<&Value>,
    ) -> Result<(String, ServiceAction), ProtocolError> {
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
        let name = match object.get("name") {
            Some(Value::String(name)) => name.clone(),
            Some(Value::Null) | None => draft
                .and_then(|draft| draft.get("selected"))
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::Validation,
                        "name is required (or select a service first)",
                    )
                })?
                .to_owned(),
            Some(_) => {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    "name must be a string",
                ));
            }
        };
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

    fn current_filter(draft: &Value) -> &str {
        draft.get("filter").and_then(Value::as_str).unwrap_or("all")
    }

    fn matches_filter(service: &ServiceInfo, filter: &str) -> bool {
        match filter {
            "all" => true,
            "running" => is_running(&service.state),
            "stopped" => !is_running(&service.state),
            "enabled" => service.enabled,
            "disabled" => !service.enabled,
            _ => true,
        }
    }

    fn selected_service<'a>(draft: &Value, services: &'a [ServiceInfo]) -> Option<&'a ServiceInfo> {
        let selected = draft
            .get("selected")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        selected
            .and_then(|name| services.iter().find(|service| service.name == name))
            .or_else(|| services.first())
    }

    fn describe_markdown(
        services: &[ServiceInfo],
        service: &ServiceInfo,
    ) -> Result<String, ProtocolError> {
        let mut out = String::new();
        out.push_str(&format!("# {}\n\n", service.name));
        out.push_str("## What is this service doing?\n\n");
        if service.description.trim().is_empty() {
            out.push_str("_No description was provided in the service manifest._\n\n");
        } else {
            out.push_str(service.description.trim());
            out.push_str("\n\n");
        }
        out.push_str("## Do we need it?\n\n");
        if service.required {
            out.push_str("- **Required at boot:** yes. The boot supervisor expects this service to come up.\n");
        } else {
            out.push_str("- **Required at boot:** no. The system can boot without this service.\n");
        }
        let dependents: Vec<&ServiceInfo> = services
            .iter()
            .filter(|candidate| {
                candidate.name != service.name
                    && candidate.needs.iter().any(|need| {
                        need == &service.name || service.provides.iter().any(|p| p == need)
                    })
            })
            .collect();
        if dependents.is_empty() {
            out.push_str(
                "- **Needed by:** no installed service depends on it or on a scheme it provides.\n",
            );
        } else {
            let names = dependents
                .iter()
                .map(|candidate| format!("`{}`", candidate.name))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("- **Needed by:** {names}.\n"));
        }
        if service.needs.is_empty() {
            out.push_str("- **Depends on:** nothing.\n");
        } else {
            out.push_str(&format!(
                "- **Depends on:** {}\n",
                service
                    .needs
                    .iter()
                    .map(|item| format!("`{item}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if service.provides.is_empty() {
            out.push_str("- **Provides:** no services.\n\n");
        } else {
            out.push_str(&format!(
                "- **Provides:** {}\n\n",
                service
                    .provides
                    .iter()
                    .map(|item| format!("`{item}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        out.push_str("## Runtime and configuration\n\n");
        out.push_str(&format!(
            "- **State:** `{}`\n- **Enabled:** {}\n",
            service.state,
            if service.enabled { "yes" } else { "no" }
        ));
        if let Some(exec) = &service.exec {
            out.push_str(&format!("- **Executable:** `{exec}`\n"));
        }
        if !service.args.is_empty() {
            out.push_str(&format!("- **Arguments:** `{}`\n", service.args.join(" ")));
        }
        if !service.restart_policy.is_empty() {
            out.push_str(&format!(
                "- **Restart:** `{}` (max {}, delay {} ms)\n",
                service.restart_policy, service.max_restarts, service.restart_delay_ms
            ));
        }
        if !service.readiness.is_empty() {
            out.push_str(&format!(
                "- **Readiness:** `{}` ({} ms)\n",
                service.readiness, service.ready_timeout_ms
            ));
        }
        if !service.grants.is_empty() {
            out.push_str(&format!(
                "- **Grants:** {}\n",
                service
                    .grants
                    .iter()
                    .map(|grant| format!("`{grant}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !service.env_keys.is_empty() {
            out.push_str(&format!(
                "- **Environment:** {}\n",
                service
                    .env_keys
                    .iter()
                    .map(|key| format!("`{key}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        Ok(out)
    }

    fn resolve_action(
        &self,
        draft: &Value,
    ) -> Result<Option<(String, ServiceAction)>, ProtocolError> {
        let Some(action_value) = Self::draft_action(draft) else {
            return Ok(None);
        };
        Ok(Some(Self::parse_action(action_value, Some(draft))?))
    }
}

fn restart_name(restart: raven_svc_manifest::Restart) -> &'static str {
    match restart {
        raven_svc_manifest::Restart::Never => "never",
        raven_svc_manifest::Restart::OnFailure => "on-failure",
        raven_svc_manifest::Restart::Always => "always",
    }
}

fn readiness_name(readiness: raven_svc_manifest::Readiness) -> &'static str {
    match readiness {
        raven_svc_manifest::Readiness::Scheme => "scheme",
        raven_svc_manifest::Readiness::Exit => "exit",
        raven_svc_manifest::Readiness::File => "file",
        raven_svc_manifest::Readiness::None => "none",
    }
}

fn is_running(state: &str) -> bool {
    matches!(state, "running" | "starting" | "restarting")
}

fn tone_for_state(state: &str) -> &'static str {
    match state {
        "running" => "success",
        "starting" | "restarting" => "warning",
        "failed" | "gave_up" => "error",
        "stopped" => "accent",
        "unavailable" => "muted",
        _ => "muted",
    }
}

fn tone_for_enabled(enabled: bool) -> &'static str {
    if enabled { "success" } else { "error" }
}

fn readonly_node(
    id: &str,
    label: &str,
    value: Value,
    tone: Option<&str>,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::ReadOnly)?;
    node.label = Some(label.to_owned());
    node.value = Some(value);
    if let Some(tone) = tone {
        node.extensions
            .insert(TONE_EXTENSION.to_owned(), json!(tone));
    }
    node.extensions
        .insert(SPACING_EXTENSION.to_owned(), json!("compact"));
    Ok(node)
}

fn table_cell(text: &str, tone: Option<&str>) -> Value {
    match tone {
        Some(tone) => json!({"text": text, "tone": tone}),
        None => json!(text),
    }
}

fn action_button(
    id: &str,
    label: &str,
    capability: &str,
    arguments: Value,
    immediate: bool,
) -> Result<ViewNode, ProtocolError> {
    let mut node = action_node(id, label, capability, Some(arguments))?;
    if immediate {
        node.extensions
            .insert(IMMEDIATE_ACTION_EXTENSION.to_owned(), json!(true));
    }
    Ok(node)
}

impl SetupModule for ServicesModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let services = self.backend.list()?;
        let ui = self.ui.lock().map_err(|_| {
            ProtocolError::new(ErrorCode::Unavailable, "services view state poisoned")
        })?;
        let filter = Self::remembered_filter(&ui);
        let selected = Self::remembered_selected(&ui, &services);
        let persistent = Self::persistent_from_services(&services, selected.as_deref(), filter);
        Ok(ProbeResult {
            class: "services".to_owned(),
            revision: revision_for(&json!(services)),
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
        let filter = Self::current_filter(draft);
        Self::parse_filter(filter)?;
        let selected = Self::selected_service(draft, &services)
            .map(|service| service.name.clone())
            .unwrap_or_default();
        let filtered: Vec<&ServiceInfo> = services
            .iter()
            .filter(|service| Self::matches_filter(service, filter))
            .collect();

        let running = services.iter().filter(|s| is_running(&s.state)).count();
        let enabled = services.iter().filter(|s| s.enabled).count();
        let failed = services
            .iter()
            .filter(|s| matches!(s.state.as_str(), "failed" | "gave_up"))
            .count();

        let mut children = Vec::new();
        let mut summary = view_node("services_summary", ViewNodeKind::Summary)?;
        summary.title = Some("Services".to_owned());
        summary.value = Some(json!(format!(
            "{} services · {} running · {} enabled · {} failed · filter={} ({} shown)",
            services.len(),
            running,
            enabled,
            failed,
            filter,
            filtered.len()
        )));
        summary
            .extensions
            .insert(SPACING_EXTENSION.to_owned(), json!("compact"));
        children.push(summary);

        let mut filter_node = view_node("services_filter", ViewNodeKind::Choice)?;
        filter_node.label = Some("Filter".to_owned());
        filter_node.value = Some(json!(filter));
        filter_node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "services.filter", "argument": "filter"}),
        );
        filter_node.extensions.insert(
            OPTIONS_EXTENSION.to_owned(),
            json!(["all", "running", "stopped", "enabled", "disabled"]),
        );
        filter_node
            .extensions
            .insert(EPHEMERAL_EXTENSION.to_owned(), json!(true));
        filter_node
            .extensions
            .insert(SPACING_EXTENSION.to_owned(), json!("compact"));
        children.push(filter_node);

        let mut rows = vec![json!(["Service", "State", "Enabled", "Restarts"])];
        for service in &filtered {
            rows.push(json!([
                table_cell(&service.name, Some("accent")),
                table_cell(&service.state, Some(tone_for_state(&service.state))),
                table_cell(
                    if service.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    Some(tone_for_enabled(service.enabled)),
                ),
                service.restarts.to_string(),
            ]));
        }
        let mut table = view_node("services_table", ViewNodeKind::Table)?;
        table.title = Some(format!("Services ({})", filtered.len()));
        table.value = Some(Value::Array(rows));
        table.extensions.insert(
            SELECTION_EXTENSION.to_owned(),
            json!({
                "capability": "services.select",
                "argument": "name",
                "key_column": 0,
                "selected": selected,
                "info_capability": "services.describe",
                "info_argument": "name",
                "info_format": "markdown",
                "ephemeral": true
            }),
        );
        table
            .extensions
            .insert(SPACING_EXTENSION.to_owned(), json!("compact"));
        children.push(table);

        let mut detail = Vec::new();
        if let Some(service) = services.iter().find(|service| service.name == selected) {
            detail.push(readonly_node(
                "service_selected",
                "Service",
                json!(service.name),
                Some("accent"),
            )?);
            detail.push(readonly_node(
                "service_state",
                "State",
                json!(service.state),
                Some(tone_for_state(&service.state)),
            )?);
            detail.push(readonly_node(
                "service_enabled",
                "Enabled",
                json!(if service.enabled {
                    "enabled"
                } else {
                    "disabled"
                }),
                Some(tone_for_enabled(service.enabled)),
            )?);
            detail.push(readonly_node(
                "service_required",
                "Required at boot",
                json!(if service.required { "yes" } else { "no" }),
                Some(if service.required { "warning" } else { "muted" }),
            )?);
            if let Some(exec) = &service.exec {
                detail.push(readonly_node(
                    "service_exec",
                    "Executable",
                    json!(exec),
                    None,
                )?);
            }
            if !service.args.is_empty() {
                detail.push(readonly_node(
                    "service_args",
                    "Arguments",
                    json!(service.args.join(" ")),
                    None,
                )?);
            }
            detail.push(readonly_node(
                "service_restarts",
                "Restarts",
                json!(service.restarts),
                None,
            )?);
            if let Some(handle) = service.handle {
                detail.push(readonly_node(
                    "service_handle",
                    "Handle",
                    json!(handle),
                    None,
                )?);
            }
            if let Some(generation) = service.generation {
                detail.push(readonly_node(
                    "service_generation",
                    "Generation",
                    json!(generation),
                    None,
                )?);
            }
            if let Some(action) = Self::draft_action(draft) {
                detail.push(readonly_node(
                    "service_pending",
                    "Pending action",
                    action.clone(),
                    Some("warning"),
                )?);
            }
        } else {
            detail.push(readonly_node(
                "service_none",
                "Selected service",
                json!("No services match the current filter"),
                Some("muted"),
            )?);
        }
        children.push(section_node(
            "service_detail_section",
            "Selected service",
            detail,
        )?);

        let info = {
            let mut node = action_node(
                "services_info",
                "Info",
                "services.describe",
                Some(json!({})),
            )?;
            node.extensions
                .insert(RESULT_FORMAT_EXTENSION.to_owned(), json!("markdown"));
            node
        };
        let actions = vec![
            info,
            action_button(
                "services_start",
                "Start",
                "services.action",
                json!({"action": "start"}),
                true,
            )?,
            action_button(
                "services_stop",
                "Stop",
                "services.action",
                json!({"action": "stop"}),
                true,
            )?,
            action_button(
                "services_restart",
                "Restart",
                "services.action",
                json!({"action": "restart"}),
                true,
            )?,
            action_button(
                "services_enable",
                "Enable",
                "services.action",
                json!({"action": "enable"}),
                true,
            )?,
            action_button(
                "services_disable",
                "Disable",
                "services.action",
                json!({"action": "disable"}),
                true,
            )?,
        ];
        let action_section = section_node("services_actions", "Actions", actions)?;
        children.push(action_section);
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
            "services.describe" => {
                let services = self.backend.list()?;
                let name = match arguments.get("name") {
                    Some(Value::String(name)) => name.clone(),
                    Some(Value::Null) | None => Self::selected_service(draft, &services)
                        .map(|service| service.name.clone())
                        .ok_or_else(|| {
                            ProtocolError::new(
                                ErrorCode::Validation,
                                "name is required (or select a service first)",
                            )
                        })?,
                    Some(_) => {
                        return Err(ProtocolError::new(
                            ErrorCode::Validation,
                            "name must be a string",
                        ));
                    }
                };
                let service = services
                    .iter()
                    .find(|service| service.name == name)
                    .ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            format!("unknown service `{name}`"),
                        )
                    })?;
                let markdown = Self::describe_markdown(&services, service)?;
                Ok(InvokeResult::query(json!({
                    "name": service.name,
                    "markdown": markdown
                })))
            }
            "services.select" => {
                let name = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?;
                self.backend.status(name)?;
                if !draft.is_object() || draft.get("services").is_none() {
                    let services = self.backend.list()?;
                    let selected = Self::default_selected(&services);
                    *draft = Self::persistent_from_services(&services, selected.as_deref(), "all");
                }
                if let Some(object) = draft.as_object_mut() {
                    object.insert("selected".to_owned(), json!(name));
                    object.insert("action".to_owned(), Value::Null);
                }
                self.update_ui(Some(name.to_owned()), None);
                Ok(InvokeResult::mutation("draft"))
            }
            "services.filter" => {
                let filter = arguments
                    .get("filter")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Validation, "filter is required")
                    })?;
                let filter = Self::parse_filter(filter)?;
                let services = self.backend.list()?;
                if !draft.is_object() || draft.get("services").is_none() {
                    let selected = Self::default_selected(&services);
                    *draft = Self::persistent_from_services(&services, selected.as_deref(), filter);
                }
                let selected = draft
                    .get("selected")
                    .and_then(Value::as_str)
                    .filter(|name| {
                        services.iter().any(|service| {
                            service.name == *name && Self::matches_filter(service, filter)
                        })
                    })
                    .map(str::to_owned)
                    .or_else(|| {
                        services
                            .iter()
                            .find(|service| Self::matches_filter(service, filter))
                            .map(|service| service.name.clone())
                    });
                let selected_name = selected.clone();
                if let Some(object) = draft.as_object_mut() {
                    object.insert("filter".to_owned(), json!(filter));
                    object.insert("selected".to_owned(), json!(selected));
                    object.insert("action".to_owned(), Value::Null);
                }
                self.update_ui(selected_name, Some(filter));
                Ok(InvokeResult::mutation("draft"))
            }
            "services.action" => {
                let (name, action) = Self::parse_action(arguments, Some(draft))?;
                self.backend.status(&name)?;
                if !draft.is_object() || draft.get("services").is_none() {
                    let services = self.backend.list()?;
                    let selected = Self::default_selected(&services);
                    *draft = Self::persistent_from_services(&services, selected.as_deref(), "all");
                }
                if let Some(object) = draft.as_object_mut() {
                    object.insert("selected".to_owned(), json!(name));
                    object.insert(
                        "action".to_owned(),
                        json!({"name": name, "action": action.as_str()}),
                    );
                }
                self.update_ui(Some(name.clone()), None);
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown services capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let mut errors = Vec::new();
        let filter = Self::current_filter(draft);
        if let Err(error) = Self::parse_filter(filter) {
            errors.push(ValidationIssue {
                path: Some("filter".to_owned()),
                code: Some("invalid".to_owned()),
                message: error.message,
            });
        }
        if let Some(action_value) = Self::draft_action(draft) {
            match Self::parse_action(action_value, Some(draft)) {
                Ok((name, _)) => {
                    if let Err(error) = self.backend.status(&name) {
                        errors.push(ValidationIssue {
                            path: Some("action".to_owned()),
                            code: Some(error.code.as_str().to_owned()),
                            message: error.message,
                        });
                    }
                }
                Err(error) => errors.push(ValidationIssue {
                    path: Some("action".to_owned()),
                    code: Some("invalid".to_owned()),
                    message: error.message,
                }),
            }
        }
        Ok(ValidationResult {
            valid: errors.is_empty(),
            errors,
            warnings: Vec::new(),
            draft_revision: "draft".to_owned(),
        })
    }

    fn plan(&self, _base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let Some((name, action)) = self.resolve_action(draft)? else {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        };
        let before = self.backend.status(&name).ok();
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
                before: before_value.clone(),
                after: Some(after.clone()),
                sensitive: false,
            }],
            steps: vec![PlanStep {
                step_id: format!("services.{name}.{}", action.as_str()),
                owner: "raven-module-services".to_owned(),
                target: format!("services.{name}"),
                action: action.as_str().to_owned(),
                field: Some("service".to_owned()),
                before: before_value,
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
        let Some((name, action)) = self.resolve_action(draft)? else {
            return Ok(ModuleApplied {
                applied: true,
                message: None,
            });
        };
        let before = self.backend.status(&name).ok();
        let already_done = before.as_ref().is_some_and(|service| match action {
            ServiceAction::Start => service.state == "running",
            ServiceAction::Stop => service.state == "stopped",
            ServiceAction::Restart => false,
            ServiceAction::Enable => service.enabled,
            ServiceAction::Disable => !service.enabled,
        });
        if !already_done {
            self.backend.control(&name, action)?;
        }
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
            message: Some(format!("{} {}", action.as_str(), name)),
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
