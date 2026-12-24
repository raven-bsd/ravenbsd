// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Shared Network class draft backed by `/etc/raven/conf.d/network.toml`.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use raven_config::{
    ConfigLoader, NETWORK_DROP_IN, NetworkConfig, NetworkMode, StaticNetwork, network_from_node,
};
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

/// Network backend contract.
pub trait NetworkBackend: Send {
    /// Read the current persistent network configuration.
    fn read_config(&self) -> Result<NetworkConfig, ProtocolError>;
    /// Persist the validated network configuration atomically.
    fn write_config(&self, config: &NetworkConfig) -> Result<(), ProtocolError>;
    /// Capture the current drop-in file for compensation.
    fn snapshot(&self) -> Result<Value, ProtocolError>;
    /// Restore a captured drop-in file.
    fn restore(&self, snapshot: &Value) -> Result<(), ProtocolError>;
}

/// Live backend reading/writing below a filesystem root.
#[derive(Clone, Debug)]
pub struct LiveNetworkBackend {
    root: PathBuf,
}

impl LiveNetworkBackend {
    /// Production backend at `/`.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
        }
    }

    /// Backend rooted at `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn drop_in_path(&self) -> PathBuf {
        self.root.join(NETWORK_DROP_IN)
    }
}

impl Default for LiveNetworkBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkBackend for LiveNetworkBackend {
    fn read_config(&self) -> Result<NetworkConfig, ProtocolError> {
        let config = ConfigLoader::new(&self.root).load().map_err(|error| {
            ProtocolError::new(
                ErrorCode::Validation,
                format!("network configuration: {error}"),
            )
        })?;
        match config.get("network") {
            Some(node) => network_from_node(node)
                .map_err(|message| ProtocolError::new(ErrorCode::Validation, message)),
            None => Ok(NetworkConfig::dhcp(None)),
        }
    }

    fn write_config(&self, config: &NetworkConfig) -> Result<(), ProtocolError> {
        raven_config::write_network_drop_in(&self.root, config)
            .map(|_| ())
            .map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Apply,
                    format!("cannot write network drop-in: {error}"),
                )
            })
    }

    fn snapshot(&self) -> Result<Value, ProtocolError> {
        match std::fs::read_to_string(self.drop_in_path()) {
            Ok(text) => Ok(json!({"drop_in": text})),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(json!({"drop_in": null}))
            }
            Err(error) => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot read network drop-in: {error}"),
            )),
        }
    }

    fn restore(&self, snapshot: &Value) -> Result<(), ProtocolError> {
        let path = self.drop_in_path();
        match snapshot.get("drop_in") {
            Some(Value::String(text)) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|error| {
                        ProtocolError::new(
                            ErrorCode::Rollback,
                            format!("cannot create {}: {error}", parent.display()),
                        )
                    })?;
                }
                raven_config::ConfigLoader::new(&self.root).load().ok();
                write_atomic(&path, text)
            }
            Some(Value::Null) => match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(ProtocolError::new(
                    ErrorCode::Rollback,
                    format!("cannot remove network drop-in: {error}"),
                )),
            },
            _ => Err(ProtocolError::new(
                ErrorCode::Rollback,
                "missing network drop-in snapshot",
            )),
        }
    }
}

fn write_atomic(path: &Path, text: &str) -> Result<(), ProtocolError> {
    use std::io::Write;
    let temp = path.with_file_name(format!(".network.toml.tmp-{}", std::process::id()));
    let result = (|| -> Result<(), ProtocolError> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp)
            .map_err(|error| {
                ProtocolError::new(ErrorCode::Rollback, format!("drop-in temp: {error}"))
            })?;
        file.write_all(text.as_bytes()).map_err(|error| {
            ProtocolError::new(ErrorCode::Rollback, format!("drop-in write: {error}"))
        })?;
        file.sync_all().map_err(|error| {
            ProtocolError::new(ErrorCode::Rollback, format!("drop-in sync: {error}"))
        })?;
        drop(file);
        std::fs::rename(&temp, path).map_err(|error| {
            ProtocolError::new(ErrorCode::Rollback, format!("drop-in rename: {error}"))
        })?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn config_to_json(config: &NetworkConfig) -> Value {
    let static_json = config.static_network.as_ref().map(|static_network| {
        json!({
            "address": static_network.address.to_string(),
            "prefix": static_network.prefix,
            "gateway": static_network.gateway.map(|gateway| gateway.to_string()),
            "dns": static_network.dns.iter().map(ToString::to_string).collect::<Vec<_>>(),
        })
    });
    json!({
        "mode": match config.mode { NetworkMode::Dhcp => "dhcp", NetworkMode::Static => "static" },
        "hostname": config.hostname,
        "mptcp": config.mptcp,
        "address": static_json.as_ref().and_then(|value| value["address"].as_str()),
        "prefix": static_json.as_ref().and_then(|value| value["prefix"].as_u64()),
        "gateway": static_json.as_ref().and_then(|value| value["gateway"].as_str()),
        "dns": static_json
            .as_ref()
            .map(|value| value["dns"].clone())
            .unwrap_or_else(|| json!([])),
    })
}

fn json_to_config(value: &Value) -> Result<NetworkConfig, ProtocolError> {
    let object = value.as_object().ok_or_else(|| {
        ProtocolError::new(
            ErrorCode::Validation,
            "network configuration must be an object",
        )
    })?;
    let allowed = [
        "mode", "hostname", "mptcp", "address", "prefix", "gateway", "dns",
    ];
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown network configuration field `{key}`"),
            ));
        }
    }
    let mode = match object.get("mode").and_then(Value::as_str).unwrap_or("dhcp") {
        "dhcp" => NetworkMode::Dhcp,
        "static" => NetworkMode::Static,
        other => {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown network mode `{other}`"),
            ));
        }
    };
    let hostname = match object.get("hostname") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => {
            raven_config::validate_hostname(name)
                .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
            Some(name.clone())
        }
        Some(_) => {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "hostname must be a string",
            ));
        }
    };
    let mptcp = match object.get("mptcp") {
        None => true,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "mptcp must be boolean",
            ));
        }
    };
    let static_network = if mode == NetworkMode::Static {
        let address = object
            .get("address")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "static address is required"))?
            .parse::<Ipv4Addr>()
            .map_err(|_| ProtocolError::new(ErrorCode::Validation, "invalid static address"))?;
        let prefix = object
            .get("prefix")
            .and_then(Value::as_u64)
            .and_then(|value| u8::try_from(value).ok())
            .ok_or_else(|| {
                ProtocolError::new(ErrorCode::Validation, "static prefix is required")
            })?;
        let gateway = match object.get("gateway") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.parse::<Ipv4Addr>().map_err(|_| {
                ProtocolError::new(ErrorCode::Validation, "invalid gateway address")
            })?),
            Some(_) => {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    "gateway must be a string",
                ));
            }
        };
        let mut dns = Vec::new();
        match object.get("dns") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let text = item.as_str().ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Validation, "dns entries must be strings")
                    })?;
                    dns.push(text.parse::<Ipv4Addr>().map_err(|_| {
                        ProtocolError::new(ErrorCode::Validation, "invalid DNS address")
                    })?);
                }
            }
            Some(_) => {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    "dns must be an array",
                ));
            }
        }
        Some(StaticNetwork {
            address,
            prefix,
            gateway,
            dns,
        })
    } else {
        None
    };
    let config = NetworkConfig {
        mptcp,
        hostname,
        mode,
        static_network,
    };
    config
        .validate()
        .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
    Ok(config)
}

/// Network module implementation.
pub struct NetworkModule {
    backend: Box<dyn NetworkBackend>,
}

impl NetworkModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl NetworkBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveNetworkBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let config = CapabilityDescriptor {
            id: "network.config".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show the persistent network configuration".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let configure = CapabilityDescriptor {
            id: "network.configure".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Update the shared network configuration draft".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "mode": {"type": "string", "enum": ["dhcp", "static"]},
                    "hostname": {"type": "string"},
                    "mptcp": {"type": "boolean"},
                    "address": {"type": "string"},
                    "prefix": {"type": "integer", "minimum": 0, "maximum": 32},
                    "gateway": {"type": "string"},
                    "dns": {"type": "array", "items": {"type": "string"}}
                },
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
            .page("interfaces", "Interfaces", 10)?
            .page("wifi", "Wi-Fi", 20)?
            .page("dns", "DNS", 30)?
            .page("routing", "Routing", 40)?
            .page("mptcp", "MPTCP", 50)?
            .capability(config)?
            .capability(configure)?;
        Ok(builder.supports_confirmed_commit(true).build())
    }

    fn current_json(&self) -> Result<Value, ProtocolError> {
        Ok(config_to_json(&self.backend.read_config()?))
    }
}

impl SetupModule for NetworkModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let config = self.backend.read_config()?;
        let persistent = config_to_json(&config);
        Ok(ProbeResult {
            class: "network".to_owned(),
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
        let config = json_to_config(draft).unwrap_or(self.backend.read_config()?);
        let text = |id: &str, label: &str, value: String| text_node(id, label, json!(value));
        let section = match page {
            "interfaces" => {
                let mut hostname = text_node(
                    "network_hostname",
                    "Hostname",
                    json!(config.hostname.clone().unwrap_or_default()),
                )?;
                hostname.extensions.insert(
                    BINDING_EXTENSION.to_owned(),
                    json!({"capability": "network.configure", "argument": "hostname"}),
                );
                let mode = text_node(
                    "network_mode",
                    "Mode",
                    json!(match config.mode {
                        NetworkMode::Dhcp => "dhcp",
                        NetworkMode::Static => "static",
                    }),
                )?;
                let address = text(
                    "network_address",
                    "Address",
                    config
                        .static_network
                        .as_ref()
                        .map(|static_network| {
                            format!("{}/{}", static_network.address, static_network.prefix)
                        })
                        .unwrap_or_else(|| "DHCP".to_owned()),
                )?;
                let action = action_node(
                    "network_apply",
                    "Apply network configuration",
                    "network.configure",
                    Some(config_to_json(&config)),
                )?;
                section_node(
                    "network_interfaces_section",
                    "Interfaces",
                    vec![mode, address, hostname, action],
                )?
            }
            "wifi" => section_node(
                "network_wifi_section",
                "Wi-Fi",
                vec![text_node(
                    "network_wifi_status",
                    "Wi-Fi",
                    json!("unavailable: no verified native Wi-Fi administration API"),
                )?],
            )?,
            "dns" => {
                let dns = config
                    .static_network
                    .as_ref()
                    .map(|static_network| {
                        static_network
                            .dns
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                section_node(
                    "network_dns_section",
                    "DNS",
                    vec![text_node("network_dns_servers", "DNS servers", json!(dns))?],
                )?
            }
            "routing" => {
                let gateway = config
                    .static_network
                    .as_ref()
                    .and_then(|static_network| static_network.gateway)
                    .map(|gateway| gateway.to_string())
                    .unwrap_or_else(|| "none".to_owned());
                section_node(
                    "network_routing_section",
                    "Routing",
                    vec![text_node(
                        "network_gateway",
                        "Default gateway",
                        json!(gateway),
                    )?],
                )?
            }
            "mptcp" => section_node(
                "network_mptcp_section",
                "MPTCP",
                vec![text_node(
                    "network_mptcp_enabled",
                    "MPTCP",
                    json!(if config.mptcp { "enabled" } else { "disabled" }),
                )?],
            )?,
            other => {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("unknown network page `{other}`"),
                ));
            }
        };
        Ok(ViewBuilder::new("Network").push(section)?.build())
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "network.config" => Ok(InvokeResult::query(self.current_json()?)),
            "network.configure" => {
                let args = arguments.as_object().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "arguments must be an object")
                })?;
                let mut merged = if draft.is_object() && draft.get("mode").is_some() {
                    draft.as_object().cloned().unwrap_or_default()
                } else {
                    match self.current_json()? {
                        Value::Object(object) => object,
                        _ => Map::new(),
                    }
                };
                for (key, value) in args {
                    merged.insert(key.clone(), value.clone());
                }
                let config = json_to_config(&Value::Object(merged))?;
                *draft = config_to_json(&config);
                Ok(InvokeResult::mutation("draft"))
            }
            "network.wifi" | "network.interfaces.live" | "network.routes.live" => {
                Err(ProtocolError::new(
                    ErrorCode::Unsupported,
                    "live network control API is not verified; persistent configuration is supported",
                ))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown network capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        match json_to_config(draft) {
            Ok(_) => Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: vec![ValidationIssue {
                    path: None,
                    code: Some("live_apply_unsupported".to_owned()),
                    message: "live interface/Wi-Fi/MPTCP control is not verified; changes are persistent configuration for boot".to_owned(),
                }],
                draft_revision: "draft".to_owned(),
            }),
            Err(error) => Ok(ValidationResult {
                valid: false,
                errors: vec![ValidationIssue {
                    path: None,
                    code: Some("invalid_network_config".to_owned()),
                    message: error.message,
                }],
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            }),
        }
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let before = base.persistent.clone();
        let config = json_to_config(draft)?;
        let after = config_to_json(&config);
        if before == after {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: vec!["live network control is not verified".to_owned()],
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        }
        let mut diff = Vec::new();
        for field in [
            "mode", "hostname", "mptcp", "address", "prefix", "gateway", "dns",
        ] {
            let old = before.get(field).cloned();
            let new = after.get(field).cloned();
            if old != new {
                diff.push(PlanDiffEntry {
                    target: format!("network.{field}"),
                    action: "set".to_owned(),
                    field: Some(field.to_owned()),
                    before: old,
                    after: new,
                    sensitive: false,
                });
            }
        }
        Ok(ModulePlan {
            diff,
            steps: vec![PlanStep {
                step_id: "network.config".to_owned(),
                owner: "raven-module-network".to_owned(),
                target: "network.drop_in".to_owned(),
                action: "write".to_owned(),
                field: None,
                before: Some(before),
                after: Some(after),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["file:/etc/raven/conf.d/network.toml".to_owned()],
                depends_on: Vec::new(),
            }],
            targets: vec!["network.config".to_owned()],
            warnings: vec![
                "live interface/Wi-Fi/MPTCP control is not verified; changes persist for boot"
                    .to_owned(),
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
        let config = json_to_config(draft)?;
        self.backend.write_config(&config)?;
        let after = config_to_json(&self.backend.read_config()?);
        if after != config_to_json(&config) {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "network configuration verification failed after apply",
            ));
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

fn revision_for(config: &Value) -> String {
    let text = serde_json::to_string(config).unwrap_or_default();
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
