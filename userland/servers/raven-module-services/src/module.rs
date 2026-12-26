// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native service listing, status and lifecycle over svcd's `svc:` scheme plus the
//! persistent service enable set in `/etc/raven/services.enable`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::catalog::{
    CapabilityDescriptor, CapabilityKind, ClassDescriptor, CliCommandDescriptor,
};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{
    ABILITIES_EXTENSION, BINDING_EXTENSION, EPHEMERAL_EXTENSION, OPTIONS_EXTENSION,
    SELECTION_EXTENSION, SPACING_EXTENSION, apply_node, section_node, view_node,
};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::manifest::manifest;

/// One staged checkbox override for a service.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PendingChange {
    state: Option<bool>,
    enabled: Option<bool>,
    restart: Option<bool>,
}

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

/// Service snapshots cached by the live backend.
#[derive(Clone, Debug, Default)]
struct BackendCache {
    /// Manifest-derived service records (including current enable state).
    configs: Option<Vec<ServiceInfo>>,
    /// Combined config + runtime snapshot served to display and navigation.
    services: Option<Vec<ServiceInfo>>,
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
    cache: Arc<Mutex<BackendCache>>,
}

impl LiveServicesBackend {
    /// Production backend rooted at `/`.
    pub fn new() -> Self {
        Self::at(PathBuf::from("/"))
    }

    /// Backend rooted at `root` for images and tests.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cache: Arc::new(Mutex::new(BackendCache::default())),
        }
    }

    /// Root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn enable_file(&self) -> PathBuf {
        self.root.join("etc/raven/services.enable")
    }

    fn configs(&self) -> Result<Vec<ServiceInfo>, ProtocolError> {
        if let Ok(cache) = self.cache.lock()
            && let Some(configs) = &cache.configs
        {
            return Ok(configs.clone());
        }
        let manifests = raven_config::load_service_state(&self.root).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot load services: {error}"),
            )
        })?;
        let mut configs: Vec<ServiceInfo> = manifests
            .manifests
            .iter()
            .map(service_from_manifest)
            .collect();
        configs.sort_by(|left, right| left.name.cmp(&right.name));
        if let Ok(mut cache) = self.cache.lock() {
            cache.configs = Some(configs.clone());
        }
        Ok(configs)
    }

    fn update_enabled_cache(&self, name: &str, enabled: bool) {
        if let Ok(mut cache) = self.cache.lock() {
            if let Some(configs) = &mut cache.configs
                && let Some(service) = configs.iter_mut().find(|service| service.name == name)
            {
                service.enabled = enabled;
            }
            if let Some(services) = &mut cache.services
                && let Some(service) = services.iter_mut().find(|service| service.name == name)
            {
                service.enabled = enabled;
            }
        }
    }

    fn update_cached_service(&self, service: &ServiceInfo) {
        if let Ok(mut cache) = self.cache.lock()
            && let Some(services) = &mut cache.services
        {
            if let Some(existing) = services
                .iter_mut()
                .find(|existing| existing.name == service.name)
            {
                *existing = service.clone();
            } else {
                services.push(service.clone());
                services.sort_by(|left, right| left.name.cmp(&right.name));
            }
        }
    }

    fn invalidate_cache(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.configs = None;
            cache.services = None;
        }
    }
}

impl Default for LiveServicesBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl ServicesBackend for LiveServicesBackend {
    fn list(&self) -> Result<Vec<ServiceInfo>, ProtocolError> {
        if let Ok(cache) = self.cache.lock()
            && let Some(services) = &cache.services
        {
            return Ok(services.clone());
        }
        let configs = self.configs()?;
        let runtime = runtime_services()?;
        let services = merge_services(configs, runtime);
        if let Ok(mut cache) = self.cache.lock() {
            cache.services = Some(services.clone());
        }
        Ok(services)
    }

    fn status(&self, name: &str) -> Result<ServiceInfo, ProtocolError> {
        let configs = self.configs()?;
        let runtime = runtime_status(name, true);
        let service = if let Some(config) = configs.iter().find(|service| service.name == name) {
            let mut service = config.clone();
            if let Some(runtime) = &runtime {
                apply_runtime(&mut service, runtime);
            } else {
                reset_runtime(&mut service);
            }
            service
        } else if let Some(runtime) = runtime {
            runtime
        } else {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown service `{name}`"),
            ));
        };
        self.update_cached_service(&service);
        Ok(service)
    }

    fn control(&mut self, name: &str, action: ServiceAction) -> Result<(), ProtocolError> {
        // Validate existence before any mutation (and before an empty enable file write).
        let known = self.configs()?.iter().any(|service| service.name == name);
        if !known {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown service `{name}`"),
            ));
        }
        match action {
            ServiceAction::Enable | ServiceAction::Disable => {
                let enabled = action == ServiceAction::Enable;
                raven_config::set_enabled(&self.root, name, enabled)
                    .map(|_| ())
                    .map_err(|error| {
                        ProtocolError::new(
                            ErrorCode::Apply,
                            format!("cannot update service `{name}` enable state: {error}"),
                        )
                    })?;
                self.update_enabled_cache(name, enabled);
                Ok(())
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
        self.invalidate_cache();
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
        self.invalidate_cache();
        Ok(())
    }
}

fn service_from_manifest(manifest: &raven_svc_manifest::Manifest) -> ServiceInfo {
    ServiceInfo {
        name: manifest.name.clone(),
        description: manifest.description.clone(),
        configured: true,
        enabled: manifest.enable,
        required: manifest.required,
        exec: Some(manifest.exec.clone()),
        args: manifest.args.clone(),
        needs: manifest.needs.clone(),
        provides: manifest.provides.clone(),
        restart_policy: restart_name(manifest.restart).to_owned(),
        max_restarts: manifest.max_restarts,
        restart_delay_ms: manifest.restart_delay_ms,
        readiness: readiness_name(manifest.readiness).to_owned(),
        ready_timeout_ms: manifest.ready_timeout_ms,
        grants: manifest.grants.clone(),
        env_keys: manifest.env.iter().map(|(key, _)| key.clone()).collect(),
        state: runtime_unavailable_state().to_owned(),
        handle: None,
        restarts: 0,
        generation: None,
    }
}

fn apply_runtime(service: &mut ServiceInfo, runtime: &ServiceInfo) {
    service.state = runtime.state.clone();
    service.handle = runtime.handle;
    service.restarts = runtime.restarts;
    service.generation = runtime.generation;
}

fn reset_runtime(service: &mut ServiceInfo) {
    service.state = runtime_unavailable_state().to_owned();
    service.handle = None;
    service.restarts = 0;
    service.generation = None;
}

fn merge_services(configs: Vec<ServiceInfo>, runtime: Vec<ServiceInfo>) -> Vec<ServiceInfo> {
    let mut services = configs;
    for manifest_service in &mut services {
        if let Some(runtime_info) = runtime
            .iter()
            .find(|service| service.name == manifest_service.name)
        {
            apply_runtime(manifest_service, runtime_info);
        } else {
            reset_runtime(manifest_service);
        }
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
    services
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
fn runtime_status(_name: &str, _include_generation: bool) -> Option<ServiceInfo> {
    None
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
        if let Ok(info) = read_runtime_status(&client, &name, false) {
            services.push(info);
        }
    }
    Ok(services)
}

#[cfg(target_os = "ravenbsd")]
fn runtime_status(name: &str, include_generation: bool) -> Option<ServiceInfo> {
    use raven_scheme::Client;

    let client = Client::new();
    read_runtime_status(&client, name, include_generation).ok()
}

#[cfg(target_os = "ravenbsd")]
fn read_runtime_status(
    client: &raven_scheme::Client,
    name: &str,
    include_generation: bool,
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
    let generation = if include_generation {
        read_runtime_generation(client, name)
    } else {
        None
    };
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
        let info = read_runtime_status(&client, name, false)?;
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
        let toggle = CapabilityDescriptor {
            id: "services.toggle".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Stage a pending service running or enabled change".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "field": {"type": "string", "enum": ["state", "enabled", "restart"]},
                    "value": {"type": "boolean"}
                },
                "required": ["name", "field", "value"],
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
        let cli_commands = vec![
            CliCommandDescriptor::new("list", "services.list"),
            CliCommandDescriptor::new("status", "services.status").positional(["name"]),
            CliCommandDescriptor::new("describe", "services.describe").positional(["name"]),
            CliCommandDescriptor::new("start", "services.action")
                .positional(["name"])
                .default_value("action", json!("start")),
            CliCommandDescriptor::new("stop", "services.action")
                .positional(["name"])
                .default_value("action", json!("stop")),
            CliCommandDescriptor::new("restart", "services.action")
                .positional(["name"])
                .default_value("action", json!("restart")),
            CliCommandDescriptor::new("enable", "services.action")
                .positional(["name"])
                .default_value("action", json!("enable")),
            CliCommandDescriptor::new("disable", "services.action")
                .positional(["name"])
                .default_value("action", json!("disable")),
        ];
        let builder = DescriptorBuilder::new(&manifest)?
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
            .capability(toggle)?
            .capability(action)?;
        Ok(builder.cli_commands(cli_commands)?.build())
    }

    fn persistent_state(selected: Option<&str>, filter: &str) -> Value {
        json!({
            "selected": selected,
            "filter": filter,
            "action": null,
            "pending": {}
        })
    }

    fn pending_changes(draft: &Value) -> BTreeMap<String, PendingChange> {
        let mut pending = BTreeMap::new();
        if let Some(entries) = draft.get("pending").and_then(Value::as_object) {
            for (name, value) in entries {
                let state = value.get("state").and_then(Value::as_bool);
                let enabled = value.get("enabled").and_then(Value::as_bool);
                let restart = value.get("restart").and_then(Value::as_bool);
                if state.is_some() || enabled.is_some() || restart.is_some() {
                    pending.insert(
                        name.clone(),
                        PendingChange {
                            state,
                            enabled,
                            restart,
                        },
                    );
                }
            }
        }
        pending
    }

    fn effective_state(service: &ServiceInfo, change: Option<&PendingChange>) -> bool {
        change
            .and_then(|change| change.state)
            .unwrap_or_else(|| is_running(&service.state))
    }

    fn effective_enabled(service: &ServiceInfo, change: Option<&PendingChange>) -> bool {
        change
            .and_then(|change| change.enabled)
            .unwrap_or(service.enabled)
    }

    fn draft_initialized(draft: &Value) -> bool {
        draft.is_object() && (draft.get("selected").is_some() || draft.get("filter").is_some())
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

    fn pending_actions(
        &self,
        draft: &Value,
    ) -> Result<Vec<(String, ServiceAction)>, ProtocolError> {
        let mut actions = Vec::new();
        for (name, change) in Self::pending_changes(draft) {
            let service = self.backend.status(&name)?;
            if let Some(running) = change.state {
                let current = is_running(&service.state);
                if running && !current {
                    actions.push((name.clone(), ServiceAction::Start));
                } else if !running && current {
                    actions.push((name.clone(), ServiceAction::Stop));
                }
            }
            if let Some(enabled) = change.enabled {
                if enabled && !service.enabled {
                    actions.push((name.clone(), ServiceAction::Enable));
                } else if !enabled && service.enabled {
                    actions.push((name.clone(), ServiceAction::Disable));
                }
            }
            if change.restart == Some(true) {
                actions.push((name.clone(), ServiceAction::Restart));
            }
        }
        if let Some((name, action)) = self.resolve_action(draft)? {
            actions.push((name, action));
        }
        Ok(actions)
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

fn table_cell(text: &str, tone: Option<&str>) -> Value {
    match tone {
        Some(tone) => json!({"text": text, "tone": tone}),
        None => json!(text),
    }
}

fn table_cell_checked(text: &str, checked: bool, tone: Option<&str>) -> Value {
    match tone {
        Some(tone) => json!({"text": text, "checked": checked, "tone": tone}),
        None => json!({"text": text, "checked": checked}),
    }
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
        let persistent = Self::persistent_state(selected.as_deref(), filter);
        Ok(ProbeResult {
            class: "services".to_owned(),
            revision: revision_for(&services),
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
        let pending = Self::pending_changes(draft);
        let selected = Self::selected_service(draft, &services)
            .map(|service| service.name.clone())
            .unwrap_or_default();
        let filtered: Vec<&ServiceInfo> = services
            .iter()
            .filter(|service| {
                let change = pending.get(&service.name);
                let running = Self::effective_state(service, change);
                let enabled = Self::effective_enabled(service, change);
                match filter {
                    "all" => true,
                    "running" => running,
                    "stopped" => !running,
                    "enabled" => enabled,
                    "disabled" => !enabled,
                    _ => false,
                }
            })
            .collect();

        let running = services
            .iter()
            .filter(|service| Self::effective_state(service, pending.get(&service.name)))
            .count();
        let enabled = services
            .iter()
            .filter(|service| Self::effective_enabled(service, pending.get(&service.name)))
            .count();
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

        let mut rows = vec![json!([
            "Service", "State", "Enabled", "Restart", "Restarts"
        ])];
        for service in &filtered {
            let change = pending.get(&service.name);
            let running = Self::effective_state(service, change);
            let enabled = Self::effective_enabled(service, change);
            let restart = change.and_then(|change| change.restart).unwrap_or(false);
            rows.push(json!([
                table_cell(&service.name, Some("accent")),
                table_cell_checked(
                    &service.state,
                    running,
                    Some(if running { "success" } else { "error" }),
                ),
                table_cell_checked(
                    if enabled { "enabled" } else { "disabled" },
                    enabled,
                    Some(if enabled { "success" } else { "error" }),
                ),
                table_cell_checked("restart", restart, None),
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
        table.extensions.insert(
            ABILITIES_EXTENSION.to_owned(),
            json!({
                "version": 1,
                "kind": "checkbox-table",
                "row_key": {"column": 0, "argument": "name"},
                "selected": selected,
                "columns": [
                    {"id": "service", "label": "Service", "kind": "text", "focusable": false},
                    {
                        "id": "state", "label": "State", "kind": "checkbox", "focusable": true,
                        "on_tone": "success", "off_tone": "error",
                        "toggle": {
                            "capability": "services.toggle",
                            "arguments": {"name": "@row.key", "field": "state", "value": "@toggled"}
                        }
                    },
                    {
                        "id": "enabled", "label": "Enabled", "kind": "checkbox", "focusable": true,
                        "on_tone": "success", "off_tone": "error",
                        "toggle": {
                            "capability": "services.toggle",
                            "arguments": {"name": "@row.key", "field": "enabled", "value": "@toggled"}
                        }
                    },
                    {
                        "id": "restart", "label": "Restart", "kind": "checkbox", "focusable": true,
                        "on_tone": "normal", "off_tone": "normal",
                        "toggle": {
                            "capability": "services.toggle",
                            "arguments": {"name": "@row.key", "field": "restart", "value": "@toggled"}
                        }
                    },
                    {"id": "restarts", "label": "Restarts", "kind": "text", "focusable": false}
                ],
                "keys": {
                    "row_previous": "up", "row_next": "down",
                    "column_previous": "left", "column_next": "right",
                    "toggle": "space", "inspect": "enter"
                },
                "inspect": {
                    "capability": "services.describe",
                    "argument": "name",
                    "format": "markdown"
                },
                "apply": {"label": "Apply"},
                "discard": {"label": "Discard"}
            }),
        );
        table
            .extensions
            .insert(SPACING_EXTENSION.to_owned(), json!("compact"));
        children.push(table);
        children.push(apply_node("services_apply", "Apply")?);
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
                let services = self.backend.list()?;
                if !services.iter().any(|service| service.name == name) {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("unknown service `{name}`"),
                    ));
                }
                if !Self::draft_initialized(draft) {
                    let selected = Self::default_selected(&services);
                    *draft = Self::persistent_state(selected.as_deref(), "all");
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
                if !Self::draft_initialized(draft) {
                    let selected = Self::default_selected(&services);
                    *draft = Self::persistent_state(selected.as_deref(), filter);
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
            "services.toggle" => {
                let name = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "name is required"))?;
                let field = arguments
                    .get("field")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Validation, "field is required")
                    })?;
                if !matches!(field, "state" | "enabled" | "restart") {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("unknown toggle field `{field}`"),
                    ));
                }
                let value = arguments
                    .get("value")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Validation, "value must be a boolean")
                    })?;
                let services = self.backend.list()?;
                let service = services
                    .iter()
                    .find(|service| service.name == name)
                    .ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            format!("unknown service `{name}`"),
                        )
                    })?;
                if !Self::draft_initialized(draft) {
                    let selected = Self::default_selected(&services);
                    *draft = Self::persistent_state(selected.as_deref(), "all");
                }
                let live = match field {
                    "state" => is_running(&service.state),
                    "enabled" => service.enabled,
                    _ => false,
                };
                let object = draft.as_object_mut().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "service draft must be an object")
                })?;
                let pending = object.entry("pending").or_insert_with(|| json!({}));
                if !pending.is_object() {
                    *pending = json!({});
                }
                let map = pending.as_object_mut().expect("pending object");
                if value == live {
                    if let Some(Value::Object(entry)) = map.get_mut(name) {
                        entry.remove(field);
                        if entry.is_empty() {
                            map.remove(name);
                        }
                    }
                } else {
                    let entry = map.entry(name.to_owned()).or_insert_with(|| json!({}));
                    if !entry.is_object() {
                        *entry = json!({});
                    }
                    entry
                        .as_object_mut()
                        .expect("pending entry")
                        .insert(field.to_owned(), json!(value));
                }
                object.insert("action".to_owned(), Value::Null);
                Ok(InvokeResult::mutation("draft"))
            }
            "services.action" => {
                let (name, action) = Self::parse_action(arguments, Some(draft))?;
                self.backend.status(&name)?;
                if !Self::draft_initialized(draft) {
                    let services = self.backend.list()?;
                    let selected = Self::default_selected(&services);
                    *draft = Self::persistent_state(selected.as_deref(), "all");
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
        let actions = self.pending_actions(draft)?;
        if actions.is_empty() {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        }
        let mut diff = Vec::new();
        let mut steps = Vec::new();
        let mut targets = Vec::new();
        for (name, action) in actions {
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
            diff.push(PlanDiffEntry {
                target: format!("services.{name}"),
                action: action.as_str().to_owned(),
                field: Some("service".to_owned()),
                before: before_value.clone(),
                after: Some(after.clone()),
                sensitive: false,
            });
            steps.push(PlanStep {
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
            });
            if !targets.contains(&format!("services.{name}")) {
                targets.push(format!("services.{name}"));
            }
        }
        Ok(ModulePlan {
            diff,
            steps,
            targets,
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
        let actions = self.pending_actions(draft)?;
        if actions.is_empty() {
            return Ok(ModuleApplied {
                applied: true,
                message: None,
            });
        }
        let mut applied = Vec::new();
        for (name, action) in actions {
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
                    ServiceAction::Stop => {
                        service.state == "stopped" || service.state == "unavailable"
                    }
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
            applied.push(format!("{} {}", action.as_str(), name));
        }
        Ok(ModuleApplied {
            applied: true,
            message: Some(applied.join(", ")),
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.backend.restore(prepared)
    }
}

fn revision_for(services: &[ServiceInfo]) -> String {
    // Runtime observations (state, handle, restarts, generation) change independently of the
    // persistent service configuration. Binding a session revision to them makes planning
    // stale as soon as it refreshes one service's status. Only configured names and enable
    // flags belong to the class revision.
    let persistent = services
        .iter()
        .filter(|service| service.configured)
        .map(|service| json!({"name": service.name, "enabled": service.enabled}))
        .collect::<Vec<_>>();
    let text = serde_json::to_string(&persistent).unwrap_or_default();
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
