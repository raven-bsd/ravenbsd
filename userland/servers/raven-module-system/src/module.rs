// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `sys:` backed system information and hostname management.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{BINDING_EXTENSION, apply_node, section_node, text_node, view_node};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNode, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::manifest::manifest;

const HOSTNAME_MAX: usize = 64;

/// System information observed from the authoritative `sys:` server and image metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemInfo {
    /// Current system hostname.
    pub hostname: String,
    /// Five `uname` fields, one per line as served by `sys:uname`.
    pub uname: String,
    /// `sys:version` text.
    pub version: String,
    /// `sys:kernel` text.
    pub kernel: String,
    /// `sys:uptime` seconds.
    pub uptime: u64,
    /// Persistent `/etc/machine-id`, when present.
    #[serde(default)]
    pub machine_id: Option<String>,
    /// Parsed `/etc/os-release` or `/usr/lib/os-release` fields.
    #[serde(default)]
    pub os_release: BTreeMap<String, String>,
}

impl SystemInfo {
    fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({"hostname": self.hostname}))
    }
}

/// Authoritative backend contract used by the System module.
pub trait SystemBackend: Send {
    /// Read current system information.
    fn read_info(&self) -> Result<SystemInfo, ProtocolError>;
    /// Set the authoritative hostname through `sysd`.
    fn write_hostname(&self, hostname: &str) -> Result<(), ProtocolError>;
}

/// Production backend backed by the `sys:` scheme and `/etc/os-release`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveSystemBackend;

impl LiveSystemBackend {
    /// Construct the live system backend.
    pub fn new() -> Self {
        Self
    }
}

impl SystemBackend for LiveSystemBackend {
    fn read_info(&self) -> Result<SystemInfo, ProtocolError> {
        let hostname = read_sys_file("hostname")?.trim().to_owned();
        let uname = read_sys_file("uname")?;
        let version = read_sys_file("version")?;
        let kernel = read_sys_file("kernel")?;
        let uptime = read_sys_file("uptime")?.trim().parse::<u64>().unwrap_or(0);
        Ok(SystemInfo {
            hostname: validate_hostname(&hostname)?,
            uname,
            version,
            kernel,
            uptime,
            machine_id: read_machine_id(),
            os_release: read_os_release(),
        })
    }

    fn write_hostname(&self, hostname: &str) -> Result<(), ProtocolError> {
        let hostname = validate_hostname(hostname)?;
        write_sys_hostname(&hostname)
    }
}

/// System module implementation.
pub struct SystemModule {
    backend: Box<dyn SystemBackend>,
}

impl SystemModule {
    /// Construct a module with an explicit backend (tests or native adapters).
    pub fn new(backend: impl SystemBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the production module.
    pub fn live() -> Self {
        Self::new(LiveSystemBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let info = CapabilityDescriptor {
            id: "system.info".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show system information".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let hostname = CapabilityDescriptor {
            id: "system.hostname".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Set the persistent system hostname".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "hostname": {"type": "string", "maxLength": HOSTNAME_MAX}
                },
                "required": ["hostname"],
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
            .page("general", "General", 10)?
            .capability(info)?
            .capability(hostname)
            .map(|builder| builder.build())
    }

    fn draft_hostname(draft: &Value) -> Result<String, ProtocolError> {
        let hostname = draft
            .get("hostname")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "hostname is required"))?;
        validate_hostname(hostname)
    }
}

impl SetupModule for SystemModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let info = self.backend.read_info()?;
        let state = json!({"hostname": info.hostname});
        Ok(ProbeResult {
            class: "system".to_owned(),
            revision: revision_for(&info.hostname),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed: info.to_value(),
            running: state.clone(),
            persistent: state,
            differences: Vec::new(),
            updated_at: timestamp(),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        if page != "general" {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown system page `{page}`"),
            ));
        }
        let info = self.backend.read_info()?;
        let hostname = draft
            .get("hostname")
            .and_then(Value::as_str)
            .unwrap_or(&info.hostname)
            .to_owned();
        let mut hostname_node = text_node("system_hostname", "Hostname", json!(hostname))?;
        hostname_node.help = Some("Hostname shown on the local network".to_owned());
        hostname_node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "system.hostname", "argument": "hostname"}),
        );
        let uname = parse_uname(&info.uname);
        let machine_id = info
            .machine_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or("not generated");
        let kernel = format_kernel(&uname, &info.kernel);
        let kernel_build = if !uname.version.is_empty() {
            uname.version.clone()
        } else {
            info.version.trim().to_owned()
        };
        let host_section = section_node(
            "system_host_section",
            "Host",
            vec![
                hostname_node,
                read_only_node("system_machine_id", "Machine ID", json!(machine_id))?,
            ],
        )?;
        let mut os_children = vec![
            read_only_node(
                "system_os_release",
                "OS",
                json!(format_os_name(&info.os_release)),
            )?,
            read_only_node(
                "system_os_version",
                "Version",
                json!(format_os_version(&info.os_release)),
            )?,
        ];
        if let Some(build) = info
            .os_release
            .get("BUILD_ID")
            .filter(|value| !value.is_empty())
        {
            os_children.push(read_only_node("system_os_build", "Build", json!(build))?);
        }
        let os_section = section_node("system_os_section", "Operating system", os_children)?;
        let kernel_section = section_node(
            "system_kernel_section",
            "Kernel",
            vec![
                read_only_node("system_kernel", "Kernel", json!(kernel))?,
                read_only_node("system_kernel_build", "Build", json!(kernel_build))?,
                read_only_node(
                    "system_architecture",
                    "Architecture",
                    json!(if uname.machine.is_empty() {
                        "unavailable"
                    } else {
                        uname.machine.as_str()
                    }),
                )?,
            ],
        )?;
        let runtime_section = section_node(
            "system_runtime_section",
            "Runtime",
            vec![read_only_node(
                "system_uptime",
                "Uptime",
                json!(format_uptime(info.uptime)),
            )?],
        )?;
        let apply = apply_node("system_apply_hostname", "Apply hostname")?;
        Ok(ViewBuilder::new("System > General")
            .push(host_section)?
            .push(os_section)?
            .push(kernel_section)?
            .push(runtime_section)?
            .push(apply)?
            .build())
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "system.info" => Ok(InvokeResult::query(self.backend.read_info()?.to_value())),
            "system.hostname" => {
                let value = arguments
                    .get("hostname")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProtocolError::new(ErrorCode::Validation, "hostname is required")
                    })?;
                let hostname = validate_hostname(value)?;
                if let Some(object) = draft.as_object_mut() {
                    object.insert("hostname".to_owned(), json!(hostname));
                } else {
                    *draft = json!({"hostname": hostname});
                }
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown system capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let mut errors = Vec::new();
        let valid = match draft.get("hostname").and_then(Value::as_str) {
            Some(hostname) => match validate_hostname(hostname) {
                Ok(_) => true,
                Err(error) => {
                    errors.push(ValidationIssue {
                        path: Some("hostname".to_owned()),
                        code: Some("invalid_hostname".to_owned()),
                        message: error.message,
                    });
                    false
                }
            },
            None => {
                errors.push(ValidationIssue {
                    path: Some("hostname".to_owned()),
                    code: Some("required".to_owned()),
                    message: "hostname is required".to_owned(),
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
        let before = base.persistent.get("hostname").cloned();
        let after = draft.get("hostname").cloned();
        if before == after {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        }
        validate_hostname(
            after
                .as_ref()
                .and_then(Value::as_str)
                .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "hostname is required"))?,
        )?;
        let diff = vec![PlanDiffEntry {
            target: "hostname".to_owned(),
            action: "set".to_owned(),
            field: Some("hostname".to_owned()),
            before: before.clone(),
            after: after.clone(),
            sensitive: false,
        }];
        let steps = vec![PlanStep {
            step_id: "system.hostname".to_owned(),
            owner: "raven-module-system".to_owned(),
            target: "hostname".to_owned(),
            action: "set".to_owned(),
            field: Some("hostname".to_owned()),
            before,
            after,
            sensitive: false,
            semantics: TransactionSemantics::Compensating,
            resources: vec!["sys.hostname".to_owned()],
            depends_on: Vec::new(),
        }];
        Ok(ModulePlan {
            diff,
            steps,
            targets: vec!["hostname".to_owned()],
            warnings: Vec::new(),
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        let info = self.backend.read_info()?;
        Ok(json!({"hostname": info.hostname}))
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let hostname = Self::draft_hostname(draft)?;
        self.backend.write_hostname(&hostname)?;
        let after = self.backend.read_info()?;
        if after.hostname != hostname {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "hostname verification failed after apply",
            ));
        }
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        let hostname = prepared
            .get("hostname")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Rollback, "missing hostname snapshot"))?;
        self.backend.write_hostname(hostname)
    }
}

fn validate_hostname(value: &str) -> Result<String, ProtocolError> {
    let value = value.strip_suffix('\n').unwrap_or(value);
    let value = value.strip_suffix('\r').unwrap_or(value);
    if value.is_empty() || value.len() > HOSTNAME_MAX {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("hostname must be 1..={HOSTNAME_MAX} bytes"),
        ));
    }
    if value.bytes().any(|byte| {
        byte == 0
            || byte == b'/'
            || byte == b'\\'
            || byte.is_ascii_control()
            || byte.is_ascii_whitespace()
    }) {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            "hostname contains an invalid character",
        ));
    }
    Ok(value.to_owned())
}

fn revision_for(hostname: &str) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in hostname.as_bytes() {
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct UnameFields {
    sysname: String,
    release: String,
    version: String,
    machine: String,
}

fn parse_uname(text: &str) -> UnameFields {
    let mut lines = text.lines();
    let sysname = lines.next().unwrap_or("").trim().to_owned();
    let _nodename = lines.next().unwrap_or("");
    let release = lines.next().unwrap_or("").trim().to_owned();
    let version = lines.next().unwrap_or("").trim().to_owned();
    let machine = lines.next().unwrap_or("").trim().to_owned();
    UnameFields {
        sysname,
        release,
        version,
        machine,
    }
}

fn format_kernel(uname: &UnameFields, fallback: &str) -> String {
    match (uname.sysname.is_empty(), uname.release.is_empty()) {
        (false, false) => format!("{} {}", uname.sysname, uname.release),
        (false, true) => uname.sysname.clone(),
        (true, false) => uname.release.clone(),
        (true, true) => {
            let fallback = fallback.trim();
            if fallback.is_empty() {
                "unavailable".to_owned()
            } else {
                fallback.to_owned()
            }
        }
    }
}

fn format_uptime(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{seconds}s")
    }
}

fn read_only_node(
    id: impl Into<String>,
    label: impl Into<String>,
    value: Value,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::ReadOnly)?;
    node.label = Some(label.into());
    node.value = Some(value);
    Ok(node)
}

fn format_os_name(fields: &BTreeMap<String, String>) -> String {
    fields
        .get("PRETTY_NAME")
        .or_else(|| fields.get("NAME"))
        .or_else(|| fields.get("ID"))
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn format_os_version(fields: &BTreeMap<String, String>) -> String {
    fields
        .get("VERSION_ID")
        .or_else(|| fields.get("VERSION"))
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn read_machine_id() -> Option<String> {
    let text = std::fs::read_to_string("/etc/machine-id").ok()?;
    let value = text.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

fn read_os_release() -> BTreeMap<String, String> {
    for path in ["/etc/os-release", "/usr/lib/os-release"] {
        if let Ok(text) = std::fs::read_to_string(path) {
            return parse_os_release(&text);
        }
    }
    BTreeMap::new()
}

fn unquote_os_release(raw: &str) -> String {
    let raw = raw.trim();
    let (quote, inner) = if let Some(rest) = raw.strip_prefix('"') {
        ('"', rest.strip_suffix('"').unwrap_or(rest))
    } else if let Some(rest) = raw.strip_prefix('\'') {
        ('\'', rest.strip_suffix('\'').unwrap_or(rest))
    } else {
        return raw.to_owned();
    };
    if quote == '\'' {
        return inner.to_owned();
    }
    let mut value = String::new();
    let mut chars = inner.chars();
    while let Some(character) = chars.next() {
        if character == '\\' {
            match chars.next() {
                Some('"') => value.push('"'),
                Some('\\') => value.push('\\'),
                Some('$') => value.push('$'),
                Some('`') => value.push('`'),
                Some(other) => {
                    value.push('\\');
                    value.push(other);
                }
                None => value.push('\\'),
            }
        } else {
            value.push(character);
        }
    }
    value
}

fn parse_os_release(text: &str) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if !key.is_empty() {
                fields.insert(key.to_owned(), unquote_os_release(value));
            }
        }
    }
    fields
}

#[cfg(target_os = "ravenbsd")]
fn read_sys_file(name: &str) -> Result<String, ProtocolError> {
    use raven_proto_fs::WIRE_OPEN_READ;
    use raven_scheme::Client;

    let path = format!("sys:{name}");
    let client = Client::new();
    let handle = client
        .open(&path, u32::from(WIRE_OPEN_READ))
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("{path}: {}", error.description()),
            )
        })?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let read = client.read(handle, 0, &mut buffer).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("{path}: {}", error.description()),
            )
        })?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(buffer.get(..read).unwrap_or_default());
    }
    let _ = client.close(handle);
    String::from_utf8(data).map_err(|_| {
        ProtocolError::new(
            ErrorCode::Unavailable,
            format!("{path}: response is not UTF-8"),
        )
    })
}

#[cfg(not(target_os = "ravenbsd"))]
fn read_sys_file(name: &str) -> Result<String, ProtocolError> {
    match name {
        "hostname" => {
            let value = std::fs::read_to_string("/proc/sys/kernel/hostname")
                .map(|text| text.trim().to_owned())
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "raven".to_owned());
            Ok(format!("{value}\n"))
        }
        "uname" => Ok(format!(
            "RavenBSD\n{}\n{}\n{}\n{}\n",
            std::env::var("HOSTNAME").unwrap_or_else(|_| "raven".to_owned()),
            std::env::consts::OS,
            "development-host",
            std::env::consts::ARCH
        )),
        "version" => Ok(format!("{} {}\n", std::env::consts::OS, "development-host")),
        "kernel" => Ok(format!(
            "RavenBSD {} development-host\n",
            std::env::consts::OS
        )),
        "uptime" => Ok("0\n".to_owned()),
        other => Err(ProtocolError::new(
            ErrorCode::Unavailable,
            format!("unknown sys: file `{other}`"),
        )),
    }
}

#[cfg(target_os = "ravenbsd")]
fn write_sys_hostname(hostname: &str) -> Result<(), ProtocolError> {
    use raven_proto_fs::{WIRE_OPEN_READ, WIRE_OPEN_WRITE};
    use raven_scheme::Client;

    let client = Client::new();
    let handle = client
        .open("sys:hostname", u32::from(WIRE_OPEN_READ | WIRE_OPEN_WRITE))
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::Apply,
                format!("sys:hostname: {}", error.description()),
            )
        })?;
    let result = client
        .write(handle, 0, hostname.as_bytes())
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::Apply,
                format!("sys:hostname: {}", error.description()),
            )
        });
    let _ = client.close(handle);
    result.map(|_| ())
}

#[cfg(not(target_os = "ravenbsd"))]
fn write_sys_hostname(_hostname: &str) -> Result<(), ProtocolError> {
    Err(ProtocolError::new(
        ErrorCode::Unsupported,
        "live hostname writes require the RavenBSD sys: scheme",
    ))
}

/// Return the System module manifest.
pub use super::manifest::manifest as system_manifest;

#[cfg(test)]
#[path = "module_ut.rs"]
mod tests;
