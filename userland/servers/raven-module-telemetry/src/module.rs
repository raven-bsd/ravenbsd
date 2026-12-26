// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! System logging configuration, observed status and log-rotation management.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{
    BINDING_EXTENSION, DIALOG_CANCEL_EXTENSION, DROPDOWN_EXTENSION, DROPDOWN_FEATURE,
    EPHEMERAL_EXTENSION, IMMEDIATE_ACTION_EXTENSION, OPTIONS_EXTENSION, TONE_EXTENSION,
    action_node, apply_node, view_node,
};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNode, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};
use raven_syslogd::{
    Destination, KEEP_COPIES_PRESETS, MAX_KEEP_COPIES, ROTATE_AFTER_MB_PRESETS, RotationConfig,
};

use super::manifest::manifest;

const PAGE_TELEMETRY: &str = "telemetry";
const CAP_STATUS: &str = "telemetry.status";
const CAP_TOGGLE: &str = "telemetry.logging.toggle";
const CAP_ROTATION_EDIT: &str = "telemetry.rotation.edit";
const CAP_ROTATION_CONFIGURE: &str = "telemetry.rotation.configure";
const CAP_ROTATION_CANCEL: &str = "telemetry.rotation.cancel";
const DIALOG_ROTATION: &str = "rotation";
const OPTION_SUGGEST: &str = "Suggest";
const OPTION_CUSTOM: &str = "Custom...";
const SIZE_SUGGEST_HELP: &str =
    "Value in megabytes — suggested from this machine's capabilities and storage.";
const SIZE_CUSTOM_HELP: &str = "Value in megabytes (1–100 MB).";
const COPIES_SUGGEST_HELP: &str =
    "Number of old copies — suggested from this machine's capabilities and storage.";
const COPIES_CUSTOM_HELP: &str = "Number of old copies to keep (1–10).";
const SERVICE_ENABLE_FILE: &str = "/etc/raven/services.enable";
const MAX_CUSTOM_COPIES: u32 = MAX_KEEP_COPIES;
const STATUS_CACHE_TTL: Duration = Duration::from_secs(1);
const MACHINE_CACHE_TTL: Duration = Duration::from_secs(30);

/// One logging service observed from the service manifest/enable set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogService {
    /// Whether a manifest exists for this service.
    pub configured: bool,
    /// Whether the service is enabled in the service enable set.
    pub enabled: bool,
    /// Whether the service is required for boot.
    pub required: bool,
    /// Executable path declared by the manifest.
    pub exec: Option<String>,
    /// Runtime state reported by `svc:`, when available.
    pub runtime: Option<String>,
}

/// Observed log-file sizes for one destination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogFileStatus {
    /// Absolute log file path.
    pub path: String,
    /// Current file size in bytes, or `None` when absent.
    pub current_bytes: Option<u64>,
    /// Number of rotated copies currently present.
    pub backup_count: u32,
    /// Combined size of rotated copies in bytes.
    pub backup_bytes: u64,
}

/// Machine capabilities used to compute a sensible rotation suggestion.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineProfile {
    /// Total physical memory in bytes.
    pub memory_bytes: Option<u64>,
    /// Number of processors.
    pub cpus: Option<u32>,
    /// Total storage capacity in bytes on the log filesystem.
    pub storage_total_bytes: Option<u64>,
    /// Free storage in bytes on the log filesystem.
    pub storage_free_bytes: Option<u64>,
}

/// Serializable mirror of the shared rotation policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotationSettings {
    /// Size in MiB at which a log file rotates.
    pub rotate_after_mb: u32,
    /// Number of old copies kept for each log file.
    pub keep_copies: u32,
}

impl From<RotationConfig> for RotationSettings {
    fn from(config: RotationConfig) -> Self {
        Self {
            rotate_after_mb: config.rotate_after_mb,
            keep_copies: config.keep_copies,
        }
    }
}

impl From<RotationSettings> for RotationConfig {
    fn from(settings: RotationSettings) -> Self {
        Self {
            rotate_after_mb: settings.rotate_after_mb,
            keep_copies: settings.keep_copies,
        }
    }
}

/// Observed telemetry status. OpenTelemetry is shown as disabled until a backend exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryStatus {
    /// `logd` status.
    pub logd: LogService,
    /// `syslogd` status.
    pub syslogd: LogService,
    /// Persistent log files and their rotated copies.
    pub files: Vec<LogFileStatus>,
    /// Current rotation policy.
    pub rotation: RotationSettings,
    /// Machine capabilities used for suggestions.
    pub machine: MachineProfile,
    /// OpenTelemetry is unavailable in this release.
    pub opentelemetry: bool,
}

/// Telemetry configuration backend.
pub trait TelemetryBackend: Send {
    /// Read current logging, file, rotation and machine status.
    fn status(&self) -> Result<TelemetryStatus, ProtocolError>;
    /// Apply saved-log enable state and rotation settings.
    fn apply_logging(
        &mut self,
        enabled: bool,
        rotation: RotationConfig,
        current: &TelemetryStatus,
    ) -> Result<(), ProtocolError>;
    /// Capture a compensation snapshot.
    fn snapshot(&self) -> Result<Value, ProtocolError>;
    /// Restore a compensation snapshot.
    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError>;
}

#[derive(Clone, Debug)]
struct CachedStatus {
    status: TelemetryStatus,
    fetched_at: Instant,
}

#[derive(Clone, Debug)]
struct CachedMachine {
    profile: MachineProfile,
    fetched_at: Instant,
}

/// Live backend backed by `/etc/services.d`, `/etc/raven/services.enable`,
/// `/etc/raven/conf.d/syslogd.toml` and (on RavenBSD) `svc:` and `file:`.
#[derive(Clone, Debug)]
pub struct LiveTelemetryBackend {
    root: PathBuf,
    status_cache: RefCell<Option<CachedStatus>>,
    machine_cache: RefCell<Option<CachedMachine>>,
}

impl LiveTelemetryBackend {
    /// Construct a live backend rooted at `/`.
    pub fn new() -> Self {
        Self::at("/")
    }

    /// Construct a backend rooted at `root` (tests and image assembly).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            status_cache: RefCell::new(None),
            machine_cache: RefCell::new(None),
        }
    }

    /// Root used for service configuration.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }

    fn rotation_path(&self) -> PathBuf {
        self.path(RotationConfig::PATH)
    }

    fn invalidate_status(&self) {
        self.status_cache.borrow_mut().take();
    }

    fn read_rotation_config(&self) -> Result<RotationConfig, ProtocolError> {
        let text = read_optional_text(&self.rotation_path())?;
        Ok(text
            .as_deref()
            .and_then(|text| RotationConfig::parse(text).ok())
            .unwrap_or_default())
    }

    fn log_directory_entries(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let Ok(entries) = std::fs::read_dir(self.path("var/log")) else {
            return names;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            if let Some(name) = file_name.to_str() {
                names.insert(name.to_owned());
            }
        }
        names
    }

    fn log_files(&self) -> Vec<LogFileStatus> {
        let present = self.log_directory_entries();
        [Destination::Messages, Destination::Auth]
            .into_iter()
            .map(|destination| {
                let file_name = Path::new(destination.path())
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                let current = present
                    .contains(file_name)
                    .then(|| {
                        std::fs::metadata(self.path(destination.path()))
                            .ok()
                            .map(|metadata| metadata.len())
                    })
                    .flatten();
                let mut backup_count = 0u32;
                let mut backup_bytes = 0u64;
                for index in 1..=MAX_KEEP_COPIES {
                    if !present.contains(&format!("{file_name}.{index}")) {
                        continue;
                    }
                    if let Ok(metadata) =
                        std::fs::metadata(self.path(&destination.backup_index(index)))
                    {
                        backup_count = backup_count.saturating_add(1);
                        backup_bytes = backup_bytes.saturating_add(metadata.len());
                    }
                }
                LogFileStatus {
                    path: destination.path().to_owned(),
                    current_bytes: current,
                    backup_count,
                    backup_bytes,
                }
            })
            .collect()
    }

    fn read_machine_profile(&self) -> MachineProfile {
        let memory_bytes = read_meminfo(&self.path("proc/meminfo"));
        let cpus = read_cpu_count(&self.path("proc/stat"));
        let (storage_total_bytes, storage_free_bytes) = if self.root == Path::new("/") {
            storage_stats()
        } else {
            (None, None)
        };
        MachineProfile {
            memory_bytes,
            cpus,
            storage_total_bytes,
            storage_free_bytes,
        }
    }

    fn machine_profile(&self) -> MachineProfile {
        {
            let cache = self.machine_cache.borrow();
            if let Some(cached) = cache.as_ref()
                && cached.fetched_at.elapsed() < MACHINE_CACHE_TTL
            {
                return cached.profile.clone();
            }
        }
        let profile = self.read_machine_profile();
        *self.machine_cache.borrow_mut() = Some(CachedMachine {
            profile: profile.clone(),
            fetched_at: Instant::now(),
        });
        profile
    }

    fn runtime_for(&self, name: &str) -> Option<String> {
        if self.root == Path::new("/") {
            runtime_state(name)
        } else {
            None
        }
    }

    fn write_rotation_config(&self, rotation: RotationConfig) -> Result<(), ProtocolError> {
        write_atomic(
            &self.rotation_path(),
            Some(rotation.render().as_bytes()),
            ErrorCode::Apply,
        )
    }

    fn restore_optional_file(
        &self,
        path: &Path,
        value: Option<&str>,
        code: ErrorCode,
    ) -> Result<(), ProtocolError> {
        write_atomic(path, value.map(str::as_bytes), code)
    }
}

impl Default for LiveTelemetryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTelemetryBackend {
    fn read_status(&self) -> Result<TelemetryStatus, ProtocolError> {
        let services = raven_config::load_service_state_for(&self.root, &["logd", "syslogd"])
            .map_err(|error| {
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
                    required: manifest.required,
                    exec: Some(manifest.exec.clone()),
                    runtime: self.runtime_for(name),
                })
                .unwrap_or(LogService {
                    configured: false,
                    enabled: false,
                    required: false,
                    exec: None,
                    runtime: None,
                })
        };
        let rotation = self.read_rotation_config()?;
        Ok(TelemetryStatus {
            logd: service("logd"),
            syslogd: service("syslogd"),
            files: self.log_files(),
            rotation: RotationSettings::from(rotation),
            machine: self.machine_profile(),
            opentelemetry: false,
        })
    }
}

impl TelemetryBackend for LiveTelemetryBackend {
    fn status(&self) -> Result<TelemetryStatus, ProtocolError> {
        {
            let cache = self.status_cache.borrow();
            if let Some(cached) = cache.as_ref()
                && cached.fetched_at.elapsed() < STATUS_CACHE_TTL
            {
                return Ok(cached.status.clone());
            }
        }
        let status = self.read_status()?;
        *self.status_cache.borrow_mut() = Some(CachedStatus {
            status: status.clone(),
            fetched_at: Instant::now(),
        });
        Ok(status)
    }

    fn apply_logging(
        &mut self,
        enabled: bool,
        rotation: RotationConfig,
        current: &TelemetryStatus,
    ) -> Result<(), ProtocolError> {
        self.invalidate_status();
        if !current.syslogd.configured {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "Saved logs are unavailable because syslogd is not installed.",
            ));
        }
        let rotation_changed = current.rotation != RotationSettings::from(rotation);
        if rotation_changed {
            self.write_rotation_config(rotation)?;
        }
        if current.syslogd.enabled != enabled {
            raven_config::set_enabled(&self.root, "syslogd", enabled).map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Apply,
                    format!("cannot update saved logs enable state: {error}"),
                )
            })?;
        }
        if self.root == Path::new("/") {
            let running = current
                .syslogd
                .runtime
                .as_deref()
                .is_some_and(runtime_is_running);
            if enabled {
                if !running {
                    control_runtime("syslogd", RuntimeAction::Start)?;
                } else if rotation_changed {
                    control_runtime("syslogd", RuntimeAction::Restart)?;
                }
            } else if running {
                control_runtime("syslogd", RuntimeAction::Stop)?;
            }
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<Value, ProtocolError> {
        let enable_file = read_optional_text(&self.path(SERVICE_ENABLE_FILE))?;
        let rotation_file = read_optional_text(&self.rotation_path())?;
        let runtime_running = if self.root == Path::new("/") {
            runtime_state("syslogd")
                .as_deref()
                .map(runtime_is_running)
                .map(Value::Bool)
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        Ok(json!({
            "enable_file": enable_file,
            "rotation_file": rotation_file,
            "runtime_running": runtime_running,
        }))
    }

    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError> {
        self.invalidate_status();
        let optional_text = |key: &str| -> Result<Option<&str>, ProtocolError> {
            match snapshot.get(key) {
                Some(Value::String(text)) => Ok(Some(text.as_str())),
                Some(Value::Null) | None => Ok(None),
                _ => Err(ProtocolError::new(
                    ErrorCode::Rollback,
                    format!("invalid logging snapshot field `{key}`"),
                )),
            }
        };
        self.restore_optional_file(
            &self.path(SERVICE_ENABLE_FILE),
            optional_text("enable_file")?,
            ErrorCode::Rollback,
        )?;
        self.restore_optional_file(
            &self.rotation_path(),
            optional_text("rotation_file")?,
            ErrorCode::Rollback,
        )?;
        if self.root == Path::new("/")
            && let Some(Value::Bool(desired)) = snapshot.get("runtime_running")
        {
            let running = runtime_state("syslogd")
                .as_deref()
                .is_some_and(runtime_is_running);
            let result = match (desired, running) {
                (true, true) => control_runtime("syslogd", RuntimeAction::Restart),
                (true, false) => control_runtime("syslogd", RuntimeAction::Start),
                (false, true) => control_runtime("syslogd", RuntimeAction::Stop),
                (false, false) => Ok(()),
            };
            result.map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Rollback,
                    format!("logging configuration was restored: {}", error.message),
                )
            })?;
        }
        Ok(())
    }
}

/// Suggest a conservative rotation policy from measured machine capabilities and storage.
pub fn suggest_rotation(machine: &MachineProfile) -> RotationConfig {
    const MIB: u64 = 1024 * 1024;
    let (Some(memory), Some(cpus), Some(free)) = (
        machine.memory_bytes,
        machine.cpus,
        machine.storage_free_bytes,
    ) else {
        return RotationConfig::default();
    };
    let low_capacity = memory < 1024 * MIB || cpus < 2;
    let max_size = if low_capacity { 5 } else { 25 };
    let max_copies = if low_capacity { 3 } else { 5 };
    let budget = (free / 100).clamp(4 * MIB, 512 * MIB);
    let total_bytes = |size_mb: u32, copies: u32| -> u64 {
        2 * (u64::from(copies) + 1) * u64::from(size_mb) * MIB
    };
    let mut size = 1u32;
    for preset in ROTATE_AFTER_MB_PRESETS.iter().rev().copied() {
        if preset <= max_size && total_bytes(preset, 1) <= budget {
            size = preset;
            break;
        }
    }
    let mut copies = 1u32;
    for preset in KEEP_COPIES_PRESETS.iter().rev().copied() {
        if preset <= max_copies && total_bytes(size, preset) <= budget {
            copies = preset;
            break;
        }
    }
    RotationConfig::new(size, copies).unwrap_or_default()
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

    fn size_choices() -> Vec<String> {
        let mut choices: Vec<String> = ROTATE_AFTER_MB_PRESETS
            .iter()
            .map(|mb| format!("{mb} MB"))
            .collect();
        choices.push(OPTION_SUGGEST.to_owned());
        choices.push(OPTION_CUSTOM.to_owned());
        choices
    }

    fn copies_choices() -> Vec<String> {
        let mut choices: Vec<String> = KEEP_COPIES_PRESETS
            .iter()
            .map(|copies| copies.to_string())
            .collect();
        choices.push(OPTION_SUGGEST.to_owned());
        choices.push(OPTION_CUSTOM.to_owned());
        choices
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let empty = json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        });
        let mutation = |id: &str, summary: &str, schema: Value| CapabilityDescriptor {
            id: id.to_owned(),
            kind: CapabilityKind::Mutation,
            summary: summary.to_owned(),
            schema,
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        };
        let status = CapabilityDescriptor {
            id: CAP_STATUS.to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show logging status, log files and rotation".to_owned(),
            schema: empty.clone(),
            semantics: None,
            confirmed_commit: None,
        };
        let toggle = mutation(CAP_TOGGLE, "Turn saved logs on or off", empty.clone());
        let edit = mutation(
            CAP_ROTATION_EDIT,
            "Open the log rotation editor",
            empty.clone(),
        );
        let configure = mutation(
            CAP_ROTATION_CONFIGURE,
            "Change the staged log rotation settings",
            json!({
                "type": "object",
                "properties": {
                    "rotate_size_choice": {
                        "type": "string",
                        "enum": Self::size_choices()
                    },
                    "rotate_after_mb": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100
                    },
                    "keep_copies_choice": {
                        "type": "string",
                        "enum": Self::copies_choices()
                    },
                    "keep_copies": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_CUSTOM_COPIES
                    }
                },
                "minProperties": 1,
                "additionalProperties": false
            }),
        );
        let cancel = mutation(CAP_ROTATION_CANCEL, "Close the log rotation editor", empty);
        Ok(DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page(PAGE_TELEMETRY, "Telemetry", 10)?
            .capability(status)?
            .capability(toggle)?
            .capability(edit)?
            .capability(configure)?
            .capability(cancel)?
            .build())
    }

    fn persistent_from_status(status: &TelemetryStatus) -> Value {
        json!({
            "persistent_logging": status.syslogd.enabled,
            "rotate_after_mb": status.rotation.rotate_after_mb,
            "keep_copies": status.rotation.keep_copies,
        })
    }
}

fn view_node_with_tone(node: &mut ViewNode, tone: &str) {
    node.extensions
        .insert(TONE_EXTENSION.to_owned(), json!(tone));
}

fn read_only_node(
    id: &str,
    label: &str,
    value: impl Into<String>,
    tone: Option<&str>,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::ReadOnly)?;
    node.label = Some(label.to_owned());
    node.value = Some(json!(value.into()));
    if let Some(tone) = tone {
        view_node_with_tone(&mut node, tone);
    }
    Ok(node)
}

fn button_node(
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

fn dialog_cancel_node(id: &str, label: &str) -> Result<ViewNode, ProtocolError> {
    let mut node = action_node(id, label, CAP_ROTATION_CANCEL, Some(json!({})))?;
    node.extensions
        .insert(DIALOG_CANCEL_EXTENSION.to_owned(), json!(true));
    Ok(node)
}

fn dropdown_choice_node(
    id: &str,
    label: &str,
    value: &str,
    options: Vec<String>,
    argument: &str,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::Choice)?;
    node.label = Some(label.to_owned());
    node.value = Some(json!(value));
    node.required = Some(vec![DROPDOWN_FEATURE.to_owned()]);
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({"capability": CAP_ROTATION_CONFIGURE, "argument": argument}),
    );
    node.extensions
        .insert(OPTIONS_EXTENSION.to_owned(), json!(options.clone()));
    node.extensions
        .insert(EPHEMERAL_EXTENSION.to_owned(), json!(true));
    node.extensions
        .insert(DROPDOWN_EXTENSION.to_owned(), json!(true));

    let mut fallback = view_node(format!("{id}_fallback"), ViewNodeKind::Choice)?;
    fallback.label = Some(label.to_owned());
    fallback.value = Some(json!(value));
    fallback.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({"capability": CAP_ROTATION_CONFIGURE, "argument": argument}),
    );
    fallback
        .extensions
        .insert(OPTIONS_EXTENSION.to_owned(), json!(options));
    fallback
        .extensions
        .insert(EPHEMERAL_EXTENSION.to_owned(), json!(true));
    node.fallback = Some(Box::new(fallback));
    Ok(node)
}

fn numeric_field_node(
    id: &str,
    label: &str,
    value: Value,
    argument: &str,
    help: &str,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::Numeric)?;
    node.label = Some(label.to_owned());
    node.value = Some(value);
    node.help = Some(help.to_owned());
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({"capability": CAP_ROTATION_CONFIGURE, "argument": argument}),
    );
    node.extensions
        .insert(EPHEMERAL_EXTENSION.to_owned(), json!(true));
    Ok(node)
}

fn dialog_kind(draft: &Value) -> Option<&str> {
    draft
        .get("dialog")
        .and_then(Value::as_str)
        .filter(|dialog| *dialog == DIALOG_ROTATION)
}

fn draft_map_mut(draft: &mut Value) -> &mut Map<String, Value> {
    if !draft.is_object() {
        *draft = json!({});
    }
    draft.as_object_mut().expect("draft object")
}

fn choose_label_for_size(rotate_after_mb: u32) -> String {
    if ROTATE_AFTER_MB_PRESETS.contains(&rotate_after_mb) {
        format!("{rotate_after_mb} MB")
    } else {
        OPTION_CUSTOM.to_owned()
    }
}

fn choose_label_for_copies(keep_copies: u32) -> String {
    if KEEP_COPIES_PRESETS.contains(&keep_copies) {
        keep_copies.to_string()
    } else {
        OPTION_CUSTOM.to_owned()
    }
}

fn parse_size_choice(label: &str) -> Option<u32> {
    label.strip_suffix(" MB")?.parse::<u32>().ok()
}

fn parse_copies_choice(label: &str) -> Option<u32> {
    label.parse::<u32>().ok()
}

fn draft_number(draft: &Value, key: &str) -> Option<u32> {
    match draft.get(key) {
        Some(Value::Number(number)) => number.as_u64().and_then(|value| u32::try_from(value).ok()),
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn draft_choice<'a>(draft: &'a Value, key: &str) -> Option<&'a str> {
    draft
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn draft_field_value(draft: &Value, key: &str) -> Value {
    match draft.get(key) {
        Some(Value::Number(number)) => Value::Number(number.clone()),
        Some(Value::String(text)) => json!(text),
        _ => json!(""),
    }
}

fn validation_error(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Validation, message)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DesiredState {
    enabled: bool,
    rotation: RotationConfig,
}

impl TelemetryModule {
    fn desired_state(
        &self,
        draft: &Value,
        status: &TelemetryStatus,
        dialog_open: bool,
    ) -> Result<DesiredState, ProtocolError> {
        let enabled = draft
            .get("persistent_logging")
            .and_then(Value::as_bool)
            .unwrap_or(status.syslogd.enabled);
        let size = draft_number(draft, "rotate_after_mb");
        let size = match size {
            Some(value) => value,
            None if dialog_open => {
                return Err(validation_error(
                    "Enter a rotation size in megabytes (1–100 MB).",
                ));
            }
            None => status.rotation.rotate_after_mb,
        };
        let copies = draft_number(draft, "keep_copies");
        let copies = match copies {
            Some(value) => value,
            None if dialog_open => {
                return Err(validation_error(
                    "Enter the number of old copies to keep (1–10).",
                ));
            }
            None => status.rotation.keep_copies,
        };
        let rotation = RotationConfig::new(size, copies).map_err(validation_error)?;
        Ok(DesiredState { enabled, rotation })
    }

    fn validate_draft(draft: &Value, dialog_open: bool) -> Result<(), ProtocolError> {
        let object = draft
            .as_object()
            .ok_or_else(|| validation_error("telemetry draft must be an object"))?;
        if let Some(value) = object.get("persistent_logging")
            && !value.is_boolean()
        {
            return Err(validation_error("persistent_logging must be boolean"));
        }
        if let Some(value) = object.get("rotate_size_choice").and_then(Value::as_str) {
            let valid = parse_size_choice(value).is_some()
                || value == OPTION_SUGGEST
                || value == OPTION_CUSTOM;
            if !valid {
                return Err(validation_error(format!(
                    "unknown rotation size option `{value}`"
                )));
            }
        }
        if let Some(value) = object.get("keep_copies_choice").and_then(Value::as_str) {
            let valid = parse_copies_choice(value).is_some()
                || value == OPTION_SUGGEST
                || value == OPTION_CUSTOM;
            if !valid {
                return Err(validation_error(format!(
                    "unknown old-copies option `{value}`"
                )));
            }
        }
        let size = draft_number(draft, "rotate_after_mb");
        let copies = draft_number(draft, "keep_copies");
        if dialog_open {
            let size = size.ok_or_else(|| {
                validation_error("Enter a rotation size in megabytes (1–100 MB).")
            })?;
            let copies = copies.ok_or_else(|| {
                validation_error("Enter the number of old copies to keep (1–10).")
            })?;
            RotationConfig::new(size, copies).map_err(validation_error)?;
        } else {
            match (size, copies) {
                (Some(size), Some(copies)) => {
                    RotationConfig::new(size, copies).map_err(validation_error)?;
                }
                (Some(size), None) => {
                    RotationConfig::new(size, 1).map_err(validation_error)?;
                }
                (None, Some(copies)) => {
                    RotationConfig::new(1, copies).map_err(validation_error)?;
                }
                (None, None) => {}
            }
        }
        Ok(())
    }

    fn view_status_nodes(status: &TelemetryStatus) -> Result<Vec<ViewNode>, ProtocolError> {
        let mut nodes = Vec::new();
        let logd_running = status
            .logd
            .runtime
            .as_deref()
            .map(runtime_is_running)
            .unwrap_or(status.logd.enabled);
        let (logd_text, logd_tone) = if !status.logd.configured {
            ("Not installed".to_owned(), Some("muted"))
        } else if logd_running {
            ("Always on · required".to_owned(), Some("success"))
        } else {
            ("Not running · required".to_owned(), Some("error"))
        };
        nodes.push(read_only_node(
            "telemetry_logd",
            "Live log buffer (logd)",
            logd_text,
            logd_tone,
        )?);

        let syslogd_running = status
            .syslogd
            .runtime
            .as_deref()
            .map(runtime_is_running)
            .unwrap_or(false);
        let syslogd_state = if !status.syslogd.configured {
            ("Not installed".to_owned(), Some("muted"))
        } else if status.syslogd.enabled {
            if syslogd_running || status.syslogd.runtime.is_none() {
                ("Running".to_owned(), Some("success"))
            } else {
                ("Enabled · not running".to_owned(), Some("error"))
            }
        } else if syslogd_running {
            ("Running · stops at reboot".to_owned(), Some("warning"))
        } else {
            ("Stopped".to_owned(), Some("muted"))
        };
        nodes.push(read_only_node(
            "telemetry_syslogd",
            "Saved logs (syslogd)",
            syslogd_state.0,
            syslogd_state.1,
        )?);

        // OpenTelemetry is intentionally visible and disabled; no capability backs it.
        nodes.push(read_only_node(
            "telemetry_opentelemetry",
            "OpenTelemetry",
            "Disabled",
            Some("muted"),
        )?);
        Ok(nodes)
    }

    fn log_files_table(status: &TelemetryStatus) -> Result<ViewNode, ProtocolError> {
        let mut rows = vec![json!(["File", "Current", "Old copies"])];
        for file in &status.files {
            let current = file
                .current_bytes
                .map(format_bytes)
                .unwrap_or_else(|| "—".to_owned());
            let copies = if file.backup_count == 0 {
                "—".to_owned()
            } else {
                format!(
                    "{} {} · {}",
                    file.backup_count,
                    if file.backup_count == 1 {
                        "copy"
                    } else {
                        "copies"
                    },
                    format_bytes(file.backup_bytes)
                )
            };
            rows.push(json!([file.path, current, copies]));
        }
        let mut table = view_node("telemetry_log_files", ViewNodeKind::Table)?;
        table.value = Some(Value::Array(rows));
        table.help = Some("Oldest copies are removed automatically.".to_owned());
        Ok(table)
    }

    fn rotation_summary_nodes(rotation: RotationSettings) -> Result<Vec<ViewNode>, ProtocolError> {
        let config = RotationConfig::from(rotation);
        Ok(vec![
            read_only_node(
                "telemetry_rotation_size",
                "Rotate after",
                format!("{} MB per file", rotation.rotate_after_mb),
                None,
            )?,
            read_only_node(
                "telemetry_rotation_copies",
                "Keep old copies",
                format!(
                    "{} {} per file",
                    rotation.keep_copies,
                    if rotation.keep_copies == 1 {
                        "copy"
                    } else {
                        "copies"
                    }
                ),
                None,
            )?,
            read_only_node(
                "telemetry_rotation_limit",
                "Space limit",
                format!("Up to {}", format_bytes(config.total_limit_bytes())),
                None,
            )?,
        ])
    }

    fn rotation_dialog_node(
        &self,
        draft: &Value,
        status: &TelemetryStatus,
    ) -> Result<ViewNode, ProtocolError> {
        let size_choice = draft_choice(draft, "rotate_size_choice")
            .filter(|choice| {
                parse_size_choice(choice).is_some()
                    || *choice == OPTION_SUGGEST
                    || *choice == OPTION_CUSTOM
            })
            .map(str::to_owned)
            .unwrap_or_else(|| choose_label_for_size(status.rotation.rotate_after_mb));
        let copies_choice = draft_choice(draft, "keep_copies_choice")
            .filter(|choice| {
                parse_copies_choice(choice).is_some()
                    || *choice == OPTION_SUGGEST
                    || *choice == OPTION_CUSTOM
            })
            .map(str::to_owned)
            .unwrap_or_else(|| choose_label_for_copies(status.rotation.keep_copies));
        let size_value = draft_field_value(draft, "rotate_after_mb");
        let copies_value = draft_field_value(draft, "keep_copies");

        let mut children = Vec::new();
        children.push(dropdown_choice_node(
            "telemetry_rotation_size_choice",
            "Rotate after",
            &size_choice,
            Self::size_choices(),
            "rotate_size_choice",
        )?);
        if matches!(size_choice.as_str(), OPTION_SUGGEST | OPTION_CUSTOM) {
            let help = if size_choice == OPTION_SUGGEST {
                SIZE_SUGGEST_HELP
            } else {
                SIZE_CUSTOM_HELP
            };
            children.push(numeric_field_node(
                "telemetry_rotation_size_value",
                "Custom size",
                size_value,
                "rotate_after_mb",
                help,
            )?);
        }
        children.push(dropdown_choice_node(
            "telemetry_rotation_copies_choice",
            "Keep old copies",
            &copies_choice,
            Self::copies_choices(),
            "keep_copies_choice",
        )?);
        if matches!(copies_choice.as_str(), OPTION_SUGGEST | OPTION_CUSTOM) {
            let help = if copies_choice == OPTION_SUGGEST {
                COPIES_SUGGEST_HELP
            } else {
                COPIES_CUSTOM_HELP
            };
            children.push(numeric_field_node(
                "telemetry_rotation_copies_value",
                "Custom copies",
                copies_value,
                "keep_copies",
                help,
            )?);
        }
        let space_text = match (
            draft_number(draft, "rotate_after_mb"),
            draft_number(draft, "keep_copies"),
        ) {
            (Some(size), Some(copies)) => match RotationConfig::new(size, copies) {
                Ok(config) => (
                    format!("Up to {}", format_bytes(config.total_limit_bytes())),
                    None,
                ),
                Err(message) => (message, Some("error")),
            },
            _ => ("Enter size and copies".to_owned(), Some("muted")),
        };
        children.push(read_only_node(
            "telemetry_rotation_space",
            "Space limit",
            space_text.0,
            space_text.1,
        )?);
        let mut help = view_node("telemetry_rotation_help", ViewNodeKind::Help)?;
        help.help = Some("Oldest copies are removed automatically.".to_owned());
        children.push(help);
        children.push(apply_node("telemetry_rotation_apply", "Apply")?);
        children.push(dialog_cancel_node("telemetry_rotation_cancel", "Cancel")?);

        let mut dialog = view_node("telemetry_rotation_dialog", ViewNodeKind::Dialogs)?;
        dialog.title = Some("Edit log rotation".to_owned());
        dialog.children = children;
        Ok(dialog)
    }

    fn view_page(&self, draft: &Value, status: &TelemetryStatus) -> Result<View, ProtocolError> {
        let mut nodes = Vec::new();
        let enabled = draft
            .get("persistent_logging")
            .and_then(Value::as_bool)
            .unwrap_or(status.syslogd.enabled);
        if status.syslogd.configured {
            nodes.push(button_node(
                "telemetry_save_logs",
                if enabled {
                    "Save logs: On"
                } else {
                    "Save logs: Off"
                },
                CAP_TOGGLE,
                json!({}),
                true,
            )?);
        }
        nodes.push(button_node(
            "telemetry_rotation_edit",
            "Edit rotation",
            CAP_ROTATION_EDIT,
            json!({}),
            false,
        )?);
        let mut status_section = view_node("telemetry_logging_section", ViewNodeKind::Section)?;
        status_section.title = Some("System logging".to_owned());
        status_section.children = Self::view_status_nodes(status)?;
        nodes.push(status_section);
        let mut files_section = view_node("telemetry_files_section", ViewNodeKind::Section)?;
        files_section.title = Some("Log files".to_owned());
        files_section.children = vec![Self::log_files_table(status)?];
        nodes.push(files_section);
        let mut rotation_section = view_node("telemetry_rotation_section", ViewNodeKind::Section)?;
        rotation_section.title = Some("Log rotation".to_owned());
        rotation_section.children = Self::rotation_summary_nodes(status.rotation)?;
        nodes.push(rotation_section);
        if dialog_kind(draft).is_some() {
            nodes.push(self.rotation_dialog_node(draft, status)?);
        }
        let mut builder = ViewBuilder::new("System > Telemetry");
        for node in nodes {
            builder = builder.push(node)?;
        }
        Ok(builder.build())
    }

    fn apply_rotation_choices(
        &self,
        draft: &mut Value,
        arguments: &Value,
    ) -> Result<(), ProtocolError> {
        let object = arguments
            .as_object()
            .ok_or_else(|| validation_error("rotation settings must be an object"))?;
        if object.is_empty() {
            return Err(validation_error(
                "at least one rotation setting is required",
            ));
        }
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                "rotate_size_choice" | "rotate_after_mb" | "keep_copies_choice" | "keep_copies"
            ) {
                return Err(validation_error(format!(
                    "unsupported rotation setting `{key}`"
                )));
            }
        }
        if dialog_kind(draft).is_none() {
            return Err(validation_error("Open the rotation editor first."));
        }
        let current_size_choice = draft_choice(draft, "rotate_size_choice").map(str::to_owned);
        let current_copies_choice = draft_choice(draft, "keep_copies_choice").map(str::to_owned);
        let needs_suggestion = object.get("rotate_size_choice").and_then(Value::as_str)
            == Some(OPTION_SUGGEST)
            || object.get("keep_copies_choice").and_then(Value::as_str) == Some(OPTION_SUGGEST)
            || (object.contains_key("rotate_after_mb")
                && current_size_choice.as_deref() == Some(OPTION_SUGGEST))
            || (object.contains_key("keep_copies")
                && current_copies_choice.as_deref() == Some(OPTION_SUGGEST));
        let suggestion = if needs_suggestion {
            Some(suggest_rotation(&self.backend.status()?.machine))
        } else {
            None
        };
        let object = draft_map_mut(draft);

        if let Some(value) = arguments.get("rotate_size_choice") {
            let choice = value
                .as_str()
                .ok_or_else(|| validation_error("rotate_size_choice must be a string"))?;
            if choice == OPTION_SUGGEST {
                let suggested = suggestion.expect("suggestion status");
                object.insert("rotate_size_choice".to_owned(), json!(OPTION_SUGGEST));
                object.insert(
                    "rotate_after_mb".to_owned(),
                    json!(suggested.rotate_after_mb),
                );
            } else if choice == OPTION_CUSTOM {
                object.insert("rotate_size_choice".to_owned(), json!(OPTION_CUSTOM));
                object.insert("rotate_after_mb".to_owned(), json!(""));
            } else if let Some(size) = parse_size_choice(choice) {
                object.insert("rotate_size_choice".to_owned(), json!(choice));
                object.insert("rotate_after_mb".to_owned(), json!(size));
            } else {
                return Err(validation_error(format!(
                    "unknown rotation size option `{choice}`"
                )));
            }
        }
        if let Some(value) = arguments.get("keep_copies_choice") {
            let choice = value
                .as_str()
                .ok_or_else(|| validation_error("keep_copies_choice must be a string"))?;
            if choice == OPTION_SUGGEST {
                let suggested = suggestion.expect("suggestion status");
                object.insert("keep_copies_choice".to_owned(), json!(OPTION_SUGGEST));
                object.insert("keep_copies".to_owned(), json!(suggested.keep_copies));
            } else if choice == OPTION_CUSTOM {
                object.insert("keep_copies_choice".to_owned(), json!(OPTION_CUSTOM));
                object.insert("keep_copies".to_owned(), json!(""));
            } else if let Some(copies) = parse_copies_choice(choice) {
                object.insert("keep_copies_choice".to_owned(), json!(choice));
                object.insert("keep_copies".to_owned(), json!(copies));
            } else {
                return Err(validation_error(format!(
                    "unknown old-copies option `{choice}`"
                )));
            }
        }
        if let Some(value) = arguments.get("rotate_after_mb") {
            let size = value
                .as_u64()
                .and_then(|number| u32::try_from(number).ok())
                .ok_or_else(|| validation_error("rotate_after_mb must be an integer"))?;
            object.insert("rotate_after_mb".to_owned(), json!(size));
            let choice = object
                .get("rotate_size_choice")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if choice == OPTION_SUGGEST {
                let suggested = suggestion.expect("suggestion status");
                if size != suggested.rotate_after_mb {
                    object.insert("rotate_size_choice".to_owned(), json!(OPTION_CUSTOM));
                }
            } else if choice != OPTION_CUSTOM {
                object.insert("rotate_size_choice".to_owned(), json!(OPTION_CUSTOM));
            }
        }
        if let Some(value) = arguments.get("keep_copies") {
            let copies = value
                .as_u64()
                .and_then(|number| u32::try_from(number).ok())
                .ok_or_else(|| validation_error("keep_copies must be an integer"))?;
            object.insert("keep_copies".to_owned(), json!(copies));
            let choice = object
                .get("keep_copies_choice")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if choice == OPTION_SUGGEST {
                let suggested = suggestion.expect("suggestion status");
                if copies != suggested.keep_copies {
                    object.insert("keep_copies_choice".to_owned(), json!(OPTION_CUSTOM));
                }
            } else if choice != OPTION_CUSTOM {
                object.insert("keep_copies_choice".to_owned(), json!(OPTION_CUSTOM));
            }
        }
        Ok(())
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
        if page != PAGE_TELEMETRY {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown telemetry page `{page}`"),
            ));
        }
        let status = self.backend.status()?;
        self.view_page(draft, &status)
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            CAP_STATUS => Ok(InvokeResult::query(
                serde_json::to_value(self.backend.status()?).map_err(|error| {
                    ProtocolError::new(ErrorCode::Operation, format!("telemetry status: {error}"))
                })?,
            )),
            CAP_TOGGLE => {
                if dialog_kind(draft).is_some() {
                    return Err(validation_error(
                        "Close the rotation editor before changing saved logs.",
                    ));
                }
                let status = self.backend.status()?;
                let current = draft
                    .get("persistent_logging")
                    .and_then(Value::as_bool)
                    .unwrap_or(status.syslogd.enabled);
                draft_map_mut(draft).insert("persistent_logging".to_owned(), json!(!current));
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_ROTATION_EDIT => {
                let status = self.backend.status()?;
                let object = draft_map_mut(draft);
                object.insert("dialog".to_owned(), json!(DIALOG_ROTATION));
                object.insert(
                    "persistent_logging".to_owned(),
                    json!(status.syslogd.enabled),
                );
                object.insert(
                    "rotate_after_mb".to_owned(),
                    json!(status.rotation.rotate_after_mb),
                );
                object.insert("keep_copies".to_owned(), json!(status.rotation.keep_copies));
                object.insert(
                    "rotate_size_choice".to_owned(),
                    json!(choose_label_for_size(status.rotation.rotate_after_mb)),
                );
                object.insert(
                    "keep_copies_choice".to_owned(),
                    json!(choose_label_for_copies(status.rotation.keep_copies)),
                );
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_ROTATION_CONFIGURE => {
                self.apply_rotation_choices(draft, arguments)?;
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_ROTATION_CANCEL => {
                let status = self.backend.status()?;
                let object = draft_map_mut(draft);
                object.remove("dialog");
                object.remove("rotate_size_choice");
                object.remove("keep_copies_choice");
                object.insert(
                    "persistent_logging".to_owned(),
                    json!(status.syslogd.enabled),
                );
                object.insert(
                    "rotate_after_mb".to_owned(),
                    json!(status.rotation.rotate_after_mb),
                );
                object.insert("keep_copies".to_owned(), json!(status.rotation.keep_copies));
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown telemetry capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let dialog_open = dialog_kind(draft).is_some();
        match Self::validate_draft(draft, dialog_open) {
            Ok(()) => Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            }),
            Err(error) if error.code == ErrorCode::Validation => Ok(ValidationResult {
                valid: false,
                errors: vec![ValidationIssue {
                    path: None,
                    code: Some("invalid".to_owned()),
                    message: error.message,
                }],
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            }),
            Err(error) => Err(error),
        }
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let status = self.backend.status()?;
        let desired = self.desired_state(draft, &status, dialog_kind(draft).is_some())?;
        let before_enabled = base
            .persistent
            .get("persistent_logging")
            .and_then(Value::as_bool)
            .unwrap_or(status.syslogd.enabled);
        let before_rotation = RotationConfig::new(
            draft_number(&base.persistent, "rotate_after_mb")
                .unwrap_or(status.rotation.rotate_after_mb),
            draft_number(&base.persistent, "keep_copies").unwrap_or(status.rotation.keep_copies),
        )
        .unwrap_or_else(|_| RotationConfig::from(status.rotation));
        let mut diff = Vec::new();
        let mut steps = Vec::new();
        if before_enabled != desired.enabled {
            let before = if before_enabled { "On" } else { "Off" };
            let after = if desired.enabled { "On" } else { "Off" };
            diff.push(PlanDiffEntry {
                target: "saved_logs".to_owned(),
                action: "set".to_owned(),
                field: Some("Saved logs".to_owned()),
                before: Some(json!(before)),
                after: Some(json!(after)),
                sensitive: false,
            });
            steps.push(PlanStep {
                step_id: "telemetry.saved_logs".to_owned(),
                owner: "raven-module-telemetry".to_owned(),
                target: "saved_logs".to_owned(),
                action: "set".to_owned(),
                field: Some("Saved logs".to_owned()),
                before: Some(json!(before)),
                after: Some(json!(after)),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["service:syslogd".to_owned()],
                depends_on: Vec::new(),
            });
        }
        if before_rotation.rotate_after_mb != desired.rotation.rotate_after_mb {
            let before = format!("{} MB", before_rotation.rotate_after_mb);
            let after = format!("{} MB", desired.rotation.rotate_after_mb);
            diff.push(PlanDiffEntry {
                target: "log_rotation.rotate_after".to_owned(),
                action: "set".to_owned(),
                field: Some("Rotate after".to_owned()),
                before: Some(json!(before)),
                after: Some(json!(after)),
                sensitive: false,
            });
            steps.push(PlanStep {
                step_id: "telemetry.rotation.size".to_owned(),
                owner: "raven-module-telemetry".to_owned(),
                target: "log_rotation.rotate_after".to_owned(),
                action: "set".to_owned(),
                field: Some("Rotate after".to_owned()),
                before: Some(json!(before)),
                after: Some(json!(after)),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec![format!("file:{}", RotationConfig::PATH)],
                depends_on: Vec::new(),
            });
        }
        if before_rotation.keep_copies != desired.rotation.keep_copies {
            let before = before_rotation.keep_copies.to_string();
            let after = desired.rotation.keep_copies.to_string();
            diff.push(PlanDiffEntry {
                target: "log_rotation.keep_copies".to_owned(),
                action: "set".to_owned(),
                field: Some("Keep old copies".to_owned()),
                before: Some(json!(before)),
                after: Some(json!(after)),
                sensitive: false,
            });
            steps.push(PlanStep {
                step_id: "telemetry.rotation.copies".to_owned(),
                owner: "raven-module-telemetry".to_owned(),
                target: "log_rotation.keep_copies".to_owned(),
                action: "set".to_owned(),
                field: Some("Keep old copies".to_owned()),
                before: Some(json!(before)),
                after: Some(json!(after)),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec![format!("file:{}", RotationConfig::PATH)],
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
        self.backend.snapshot()
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let status = self.backend.status()?;
        let desired = self.desired_state(draft, &status, dialog_kind(draft).is_some())?;
        self.backend
            .apply_logging(desired.enabled, desired.rotation, &status)?;
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.backend.restore(prepared).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Rollback,
                format!(
                    "logging configuration was restored but not fully reactivated: {}",
                    error.message
                ),
            )
        })
    }
}

fn read_optional_text(path: &Path) -> Result<Option<String>, ProtocolError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ProtocolError::new(
            ErrorCode::Unavailable,
            format!("cannot read {}: {error}", path.display()),
        )),
    }
}

fn write_atomic(path: &Path, bytes: Option<&[u8]>, code: ErrorCode) -> Result<(), ProtocolError> {
    let Some(bytes) = bytes else {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ProtocolError::new(
                code,
                format!("cannot remove {}: {error}", path.display()),
            )),
        };
    };
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| {
        ProtocolError::new(code, format!("cannot create {}: {error}", parent.display()))
    })?;
    let temp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("config"),
        std::process::id()
    ));
    let result = (|| -> Result<(), ProtocolError> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp)
            .map_err(|error| {
                ProtocolError::new(code, format!("cannot open {}: {error}", temp.display()))
            })?;
        file.write_all(bytes).map_err(|error| {
            ProtocolError::new(code, format!("cannot write {}: {error}", temp.display()))
        })?;
        file.sync_all().map_err(|error| {
            ProtocolError::new(code, format!("cannot sync {}: {error}", temp.display()))
        })?;
        drop(file);
        std::fs::rename(&temp, path).map_err(|error| {
            ProtocolError::new(code, format!("cannot replace {}: {error}", path.display()))
        })?;
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn runtime_is_running(state: &str) -> bool {
    matches!(state, "running" | "starting" | "restarting")
}

#[cfg(not(target_os = "ravenbsd"))]
fn runtime_state(_name: &str) -> Option<String> {
    None
}

#[cfg(target_os = "ravenbsd")]
fn runtime_state(name: &str) -> Option<String> {
    use raven_proto_fs::WIRE_OPEN_READ;
    use raven_proto_svc::Status;
    use raven_scheme::Client;

    let client = Client::new();
    let path = format!("svc:/{name}");
    let handle = client.open(&path, u32::from(WIRE_OPEN_READ)).ok()?;
    let mut buffer = [0u8; 128];
    let read = client.read(handle, 0, &mut buffer).ok()?;
    let _ = client.close(handle);
    let status = Status::decode(buffer.get(..read)?).ok()?;
    Some(status.state.as_str().to_owned())
}

#[cfg(not(target_os = "ravenbsd"))]
fn storage_stats() -> (Option<u64>, Option<u64>) {
    (None, None)
}

fn read_meminfo(path: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some("MemTotal:") {
            let kilobytes = parts.next()?.parse::<u64>().ok()?;
            return kilobytes.checked_mul(1024);
        }
    }
    None
}

fn read_cpu_count(path: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut count = 0u32;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("cpu")
            && rest.starts_with(|character: char| character.is_ascii_digit())
        {
            count = count.saturating_add(1);
        }
    }
    (count > 0).then_some(count)
}

#[cfg(target_os = "ravenbsd")]
fn storage_stats() -> (Option<u64>, Option<u64>) {
    use raven_proto_fs::{Call, CallRequest, CallResponse, WIRE_OPEN_READ};
    use raven_scheme::Client;

    fn read() -> Option<(u64, u64)> {
        let client = Client::new();
        let handle = client.open("file:/", u32::from(WIRE_OPEN_READ)).ok()?;
        let request = CallRequest::new(Call::Statfs);
        let mut response = [0u8; 64];
        let length = client.call_typed(handle, &request, &mut response).ok();
        let _ = client.close(handle);
        let length = length?;
        let CallResponse::StatFs { status: 0, statfs } =
            CallResponse::decode(request.op(), response.get(..length)?).ok()?
        else {
            return None;
        };
        let block_size = u64::from(statfs.block_size);
        Some((
            statfs.blocks.checked_mul(block_size)?,
            statfs.free_blocks.checked_mul(block_size)?,
        ))
    }
    match read() {
        Some((total, free)) => (Some(total), Some(free)),
        None => (None, None),
    }
}

#[cfg(target_os = "ravenbsd")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeAction {
    Start,
    Stop,
    Restart,
}

#[cfg(not(target_os = "ravenbsd"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeAction {
    Start,
    Stop,
    Restart,
}

#[cfg(not(target_os = "ravenbsd"))]
fn control_runtime(_name: &str, _action: RuntimeAction) -> Result<(), ProtocolError> {
    Ok(())
}

#[cfg(target_os = "ravenbsd")]
fn control_runtime(name: &str, action: RuntimeAction) -> Result<(), ProtocolError> {
    use raven_proto_fs::WIRE_OPEN_READ;
    use raven_proto_svc::Op;
    use raven_scheme::Client;

    let op = match action {
        RuntimeAction::Start => Op::Start,
        RuntimeAction::Stop => Op::Stop,
        RuntimeAction::Restart => Op::Restart,
    };
    let client = Client::new();
    let path = format!("svc:/{name}");
    let handle = client
        .open(&path, u32::from(WIRE_OPEN_READ))
        .map_err(|error| {
            ProtocolError::new(ErrorCode::Apply, format!("{path}: {}", error.description()))
        })?;
    let mut response = [0u8; 1];
    let result = client.call(handle, &[op.as_u8()], &mut response);
    let _ = client.close(handle);
    result.map_err(|error| {
        ProtocolError::new(
            ErrorCode::Apply,
            format!("{path} {:?}: {}", action, error.description()),
        )
    })?;
    for _ in 0..200 {
        let state = runtime_state(name).unwrap_or_else(|| "unavailable".to_owned());
        let done = match action {
            RuntimeAction::Start | RuntimeAction::Restart => state == "running",
            RuntimeAction::Stop => state == "stopped",
        };
        if done {
            return Ok(());
        }
        if matches!(state.as_str(), "failed" | "gave_up") {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                format!("service `{name}` ended in state `{state}`"),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err(ProtocolError::new(
        ErrorCode::Apply,
        format!("service `{name}` did not reach the requested state"),
    ))
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        let value = (bytes + 512) / KIB;
        format!("{value} KB")
    } else if bytes < GIB {
        let rounded = ((bytes as f64 / MIB as f64) * 10.0).round() / 10.0;
        if (rounded.fract()).abs() < f64::EPSILON {
            format!("{rounded:.0} MB")
        } else {
            format!("{rounded:.1} MB")
        }
    } else {
        let rounded = ((bytes as f64 / GIB as f64) * 10.0).round() / 10.0;
        if (rounded.fract()).abs() < f64::EPSILON {
            format!("{rounded:.0} GB")
        } else {
            format!("{rounded:.1} GB")
        }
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
