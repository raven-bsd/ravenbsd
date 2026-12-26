// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! System wall-clock, timezone, and network-time configuration.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use raven_libc_time::tz::NO_ZONE;
use raven_libc_time::tz::convert::{gmtime_r, localtime_r};
use raven_libc_time::tz::mktime::mktime;
use raven_libc_time::tz::tzif::{TZLOAD_TZSTRING, parse_tzif};
use raven_libc_time::{Tm, TzState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{
    BINDING_EXTENSION, OPTIONS_EXTENSION, PICKER_EXTENSION, apply_node, section_node, text_node,
    view_node,
};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNode, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::manifest::manifest;
use super::zones;

const MAX_UNIX_SECONDS: i64 = 253_402_300_799;
const TIME_CONFIG: &str = "etc/raven/conf.d/time.toml";
const LOCALTIME: &str = "etc/localtime";
const ZONEINFO_DIR: &str = "usr/share/zoneinfo";
const SNTPD_MANIFEST: &str = "etc/services.d/sntpd.toml";
const SERVICES_ENABLE: &str = "etc/raven/services.enable";
const SNTPD_NAME: &str = "sntpd";
const MAX_NTP_SERVERS: usize = 8;
const DEFAULT_NTP_SERVERS: &[&str] = &["time.cloudflare.com", "time.google.com"];

/// Current wall-clock snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockState {
    /// Unix seconds.
    pub unix_seconds: i64,
    /// Nanoseconds within the second.
    pub nanoseconds: u32,
}

/// Persistent time configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeConfig {
    /// Selected IANA timezone identifier.
    pub timezone: String,
    /// Configured network-time servers.
    pub ntp_servers: Vec<String>,
}

/// Observed network-time service state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NtpStatus {
    /// Whether `/etc/services.d/sntpd.toml` exists.
    pub configured: bool,
    /// Whether network time is enabled.
    pub enabled: bool,
    /// Runtime supervisor state, when available.
    pub runtime: Option<String>,
}

/// Time backend contract.
pub trait TimeBackend: Send {
    /// Read the current wall clock.
    fn read_clock(&self) -> Result<ClockState, ProtocolError>;
    /// Set the current wall clock.
    fn set_clock(&self, unix_seconds: i64) -> Result<(), ProtocolError>;
    /// Read persistent time configuration.
    fn read_config(&self) -> Result<TimeConfig, ProtocolError>;
    /// Read network-time service status.
    fn ntp_status(&self) -> Result<NtpStatus, ProtocolError>;
    /// Persist timezone bytes, configuration, and network-time settings.
    fn write_config(
        &mut self,
        config: &TimeConfig,
        ntp_enabled: bool,
        tzif: &[u8],
    ) -> Result<(), ProtocolError>;
    /// Capture a compensation snapshot.
    fn snapshot(&self) -> Result<Value, ProtocolError>;
    /// Restore a compensation snapshot.
    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError>;
}

#[derive(Clone, Debug)]
struct CachedTimeState {
    config: TimeConfig,
    ntp: NtpStatus,
}

/// Live backend using CLOCK_REALTIME, `/etc/raven/conf.d/time.toml`, `/etc/localtime`,
/// and the sntpd service manifest/enable state.
#[derive(Clone, Debug)]
pub struct LiveTimeBackend {
    root: PathBuf,
    cache: Arc<Mutex<Option<CachedTimeState>>>,
}

impl LiveTimeBackend {
    /// Production backend rooted at `/`.
    pub fn new() -> Self {
        Self::at(PathBuf::from("/"))
    }

    /// Backend rooted at `root` for image/tests.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cache: Arc::new(Mutex::new(None)),
        }
    }

    /// Root used for configuration.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn invalidate_cache(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            *cache = None;
        }
    }

    fn load_state(&self) -> Result<CachedTimeState, ProtocolError> {
        if let Ok(cache) = self.cache.lock()
            && let Some(state) = cache.as_ref()
        {
            return Ok(state.clone());
        }
        let loaded = raven_config::ConfigLoader::new(&self.root)
            .load()
            .map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("time configuration: {error}"),
                )
            })?;
        let timezone = loaded
            .get("time.timezone")
            .and_then(|node| node.as_str())
            .map(str::to_owned)
            .filter(|zone| zones::find(zone).is_some())
            .unwrap_or_else(|| "UTC".to_owned());
        let services = raven_config::load_service_state(&self.root).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot load service manifests: {error}"),
            )
        })?;
        let service = services
            .manifests
            .iter()
            .find(|manifest| manifest.name == SNTPD_NAME);
        let ntp_servers = service
            .map(|manifest| sntpd_servers(&manifest.args))
            .unwrap_or_default();
        let ntp = NtpStatus {
            configured: service.is_some(),
            enabled: service.is_some_and(|manifest| manifest.enable),
            runtime: None,
        };
        let state = CachedTimeState {
            config: TimeConfig {
                timezone,
                ntp_servers,
            },
            ntp,
        };
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Some(state.clone());
        }
        Ok(state)
    }

    fn control_ntp(&self, action: &str) -> Result<(), ProtocolError> {
        if self.root != Path::new("/") {
            return Ok(());
        }
        let output = Command::new("/usr/bin/svcctl")
            .args([action, SNTPD_NAME])
            .output()
            .map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Apply,
                    format!("cannot run svcctl {action} {SNTPD_NAME}: {error}"),
                )
            })?;
        if output.status.success() {
            return Ok(());
        }
        let detail = String::from_utf8_lossy(&output.stderr);
        Err(ProtocolError::new(
            ErrorCode::Apply,
            format!("svcctl {action} {SNTPD_NAME} failed: {}", detail.trim()),
        ))
    }

    fn write_timezone(&self, timezone: &str, tzif: &[u8]) -> Result<(), ProtocolError> {
        let localtime = self.path(LOCALTIME);
        write_atomic(&localtime, tzif, ErrorCode::Apply)?;
        let zone_path = self.path(ZONEINFO_DIR).join(timezone);
        write_atomic(&zone_path, tzif, ErrorCode::Apply)?;
        let config_path = self.path(TIME_CONFIG);
        let text = format!(
            "# SPDX-License-Identifier: BSD-3-Clause\n# Managed by Raven Setup Date & Time.\n\n[time]\ntimezone = \"{timezone}\"\n"
        );
        write_atomic(&config_path, text.as_bytes(), ErrorCode::Apply)
    }

    fn write_ntp_servers(&self, servers: &[String]) -> Result<(), ProtocolError> {
        let path = self.path(SNTPD_MANIFEST);
        let text = fs::read_to_string(&path).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Apply,
                format!("cannot read {}: {error}", path.display()),
            )
        })?;
        let mut value: toml::Value = toml::from_str(&text).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Validation,
                format!("invalid sntpd manifest: {error}"),
            )
        })?;
        let table = value.as_table_mut().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Validation, "sntpd manifest is not a table")
        })?;
        let mut args = vec![toml::Value::String("sntpd".to_owned())];
        args.extend(servers.iter().cloned().map(toml::Value::String));
        table.insert("args".to_owned(), toml::Value::Array(args));
        let rendered = toml::to_string(&value).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Apply,
                format!("cannot render sntpd manifest: {error}"),
            )
        })?;
        write_atomic(&path, rendered.as_bytes(), ErrorCode::Apply)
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

    fn read_config(&self) -> Result<TimeConfig, ProtocolError> {
        Ok(self.load_state()?.config)
    }

    fn ntp_status(&self) -> Result<NtpStatus, ProtocolError> {
        Ok(self.load_state()?.ntp)
    }

    fn write_config(
        &mut self,
        config: &TimeConfig,
        ntp_enabled: bool,
        tzif: &[u8],
    ) -> Result<(), ProtocolError> {
        let current = self.load_state()?;
        let current = current.config;
        let current_ntp = self.load_state()?.ntp;
        self.invalidate_cache();
        if current.timezone != config.timezone
            || !self.path(LOCALTIME).exists()
            || !self.path(TIME_CONFIG).exists()
        {
            self.write_timezone(&config.timezone, tzif)?;
        }
        let servers_changed = current.ntp_servers != config.ntp_servers;
        if servers_changed {
            self.write_ntp_servers(&config.ntp_servers)?;
        }
        if current_ntp.configured && current_ntp.enabled != ntp_enabled {
            raven_config::set_enabled(&self.root, SNTPD_NAME, ntp_enabled).map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Apply,
                    format!("cannot update sntpd enable state: {error}"),
                )
            })?;
        }
        if current_ntp.configured {
            if current_ntp.enabled != ntp_enabled {
                self.control_ntp(if ntp_enabled { "start" } else { "stop" })?;
            } else if servers_changed && ntp_enabled {
                self.control_ntp("restart")?;
            }
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<Value, ProtocolError> {
        let localtime = read_optional_bytes(&self.path(LOCALTIME))?.map(|bytes| hex_encode(&bytes));
        let time_config = read_optional_text(&self.path(TIME_CONFIG))?;
        let sntpd_manifest = read_optional_text(&self.path(SNTPD_MANIFEST))?;
        let services_enable = read_optional_text(&self.path(SERVICES_ENABLE))?;
        let clock = self.read_clock()?;
        let ntp = self.ntp_status()?;
        Ok(json!({
            "localtime": localtime,
            "time_config": time_config,
            "sntpd_manifest": sntpd_manifest,
            "services_enable": services_enable,
            "clock_seconds": clock.unix_seconds,
            "ntp_enabled": ntp.enabled,
        }))
    }

    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError> {
        let restore_clock = snapshot
            .get("restore_clock")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        match snapshot.get("localtime") {
            Some(Value::String(encoded)) => {
                let bytes = hex_decode(encoded).ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Rollback, "invalid localtime snapshot")
                })?;
                write_atomic(&self.path(LOCALTIME), &bytes, ErrorCode::Rollback)?;
            }
            Some(Value::Null) => remove_if_present(&self.path(LOCALTIME))?,
            _ => {}
        }
        restore_optional_text(&self.path(TIME_CONFIG), snapshot.get("time_config"))?;
        restore_optional_text(&self.path(SNTPD_MANIFEST), snapshot.get("sntpd_manifest"))?;
        restore_optional_text(&self.path(SERVICES_ENABLE), snapshot.get("services_enable"))?;
        if restore_clock
            && let Some(seconds) = snapshot.get("clock_seconds").and_then(Value::as_i64)
        {
            self.set_clock(seconds)?;
        }
        self.invalidate_cache();
        if self.root == Path::new("/") {
            let enabled = snapshot
                .get("ntp_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let _ = self.control_ntp(if enabled { "restart" } else { "stop" });
        }
        Ok(())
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
            summary: "Show current local time, UTC time, timezone, and network time".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let zones = CapabilityDescriptor {
            id: "time.zones".to_owned(),
            kind: CapabilityKind::Query,
            summary: "List available IANA time zones".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let configure = CapabilityDescriptor {
            id: "time.configure".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Stage date, time, timezone, or network-time changes".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "date": {"type": "string"},
                    "time": {"type": "string"},
                    "timezone": {"type": "string"},
                    "ntp_enabled": {"type": "boolean"},
                    "ntp_servers": {"type": "string"}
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
            .page("date_time", "Date & Time", 10)?
            .capability(status)?
            .capability(zones)?
            .capability(configure)
            .map(|builder| builder.build())
    }

    fn status_json(&self) -> Result<Value, ProtocolError> {
        let clock = self.backend.read_clock()?;
        let config = self.backend.read_config()?;
        let ntp = self.backend.ntp_status()?;
        let state = zone_state(&config.timezone)?;
        Ok(json!({
            "unix_seconds": clock.unix_seconds,
            "local_time": format_local_human(clock.unix_seconds, &state, &config.timezone),
            "utc_time": format_utc(clock.unix_seconds),
            "timezone": config.timezone,
            "ntp_enabled": ntp.enabled,
            "ntp_configured": ntp.configured,
            "ntp_servers": config.ntp_servers,
            "ntp_runtime": ntp.runtime,
        }))
    }

    fn baseline_draft(&self) -> Result<Value, ProtocolError> {
        let clock = self.backend.read_clock()?;
        let config = self.backend.read_config()?;
        let ntp = self.backend.ntp_status()?;
        let state = zone_state(&config.timezone)?;
        Ok(json!({
            "date": format_date(clock.unix_seconds, &state),
            "time": format_time(clock.unix_seconds, &state),
            "timezone": config.timezone,
            "ntp_enabled": ntp.enabled,
            "ntp_servers": config.ntp_servers.join(", "),
            "clock_edited": false,
        }))
    }

    fn ensure_draft(&self, draft: &mut Value) -> Result<(), ProtocolError> {
        if draft.get("timezone").and_then(Value::as_str).is_none()
            || draft.get("date").and_then(Value::as_str).is_none()
            || draft.get("time").and_then(Value::as_str).is_none()
        {
            *draft = self.baseline_draft()?;
        }
        if !draft.get("clock_edited").is_some_and(Value::is_boolean)
            && let Some(object) = draft.as_object_mut()
        {
            object.insert("clock_edited".to_owned(), json!(false));
        }
        Ok(())
    }
}

impl SetupModule for TimeModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let clock = self.backend.read_clock()?;
        let config = self.backend.read_config()?;
        let ntp = self.backend.ntp_status()?;
        let state = zone_state(&config.timezone)?;
        let persistent = json!({
            "date": format_date(clock.unix_seconds, &state),
            "time": format_time(clock.unix_seconds, &state),
            "timezone": config.timezone,
            "ntp_enabled": ntp.enabled,
            "ntp_servers": config.ntp_servers.join(", "),
            "clock_edited": false,
        });
        let observed = json!({
            "unix_seconds": clock.unix_seconds,
            "local_time": format_local_human(clock.unix_seconds, &state, &config.timezone),
            "utc_time": format_utc(clock.unix_seconds),
            "timezone": config.timezone,
            "ntp": {
                "configured": ntp.configured,
                "enabled": ntp.enabled,
                "servers": config.ntp_servers,
                "runtime": ntp.runtime,
            }
        });
        Ok(ProbeResult {
            class: "time".to_owned(),
            revision: revision_for(&config, ntp.enabled),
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
        let config = self.backend.read_config()?;
        let ntp = self.backend.ntp_status()?;
        let mut initial = draft.clone();
        self.ensure_draft(&mut initial)?;
        let timezone = initial
            .get("timezone")
            .and_then(Value::as_str)
            .unwrap_or(&config.timezone)
            .to_owned();
        let state = zone_state(&timezone)?;
        let date = initial
            .get("date")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let time = initial
            .get("time")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let ntp_enabled = initial
            .get("ntp_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(ntp.enabled);
        let ntp_servers = initial
            .get("ntp_servers")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| config.ntp_servers.join(", "));

        let now_section = section_node(
            "time_now_section",
            "Current time",
            vec![
                read_only_node(
                    "time_local_date",
                    "Local date",
                    json!(format_local_date_human(clock.unix_seconds, &state)),
                )?,
                read_only_node(
                    "time_local_time",
                    "Local time",
                    json!(format_local_time_human(
                        clock.unix_seconds,
                        &state,
                        &timezone
                    )),
                )?,
                read_only_node(
                    "time_utc",
                    "UTC time",
                    json!(format_utc(clock.unix_seconds)),
                )?,
            ],
        )?;

        let picker = json!({
            "kind": "datetime",
            "date_field": "time_date",
            "time_field": "time_time",
            "context_field": "time_timezone",
            "today": format_date(clock.unix_seconds, &state),
        });
        let mut date_node = text_node("time_date", "Date", json!(date))?;
        date_node.help = Some("Local calendar date, YYYY-MM-DD — Enter opens calendar".to_owned());
        date_node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "time.configure", "argument": "date"}),
        );
        date_node
            .extensions
            .insert(PICKER_EXTENSION.to_owned(), picker.clone());
        let mut time_node = text_node("time_time", "Time", json!(time))?;
        time_node.help = Some("24-hour local time, HH:MM:SS — Enter opens calendar".to_owned());
        time_node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "time.configure", "argument": "time"}),
        );
        time_node
            .extensions
            .insert(PICKER_EXTENSION.to_owned(), picker);
        let mut zone_node = view_node("time_timezone", ViewNodeKind::Choice)?;
        zone_node.label = Some("Time zone".to_owned());
        zone_node.value = Some(json!(timezone));
        zone_node.help = Some("IANA timezone — Enter opens searchable list".to_owned());
        zone_node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "time.configure", "argument": "timezone"}),
        );
        zone_node
            .extensions
            .insert(OPTIONS_EXTENSION.to_owned(), json!(zones::ids()));
        let set_section = section_node(
            "time_set_section",
            "Set date and time",
            vec![date_node, time_node, zone_node],
        )?;

        let mut ntp_node = view_node("time_ntp_enabled", ViewNodeKind::Boolean)?;
        ntp_node.label = Some("Auto sync".to_owned());
        ntp_node.value = Some(json!(ntp_enabled));
        ntp_node.help = Some("Keep the clock synced over the network with sntpd".to_owned());
        ntp_node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "time.configure", "argument": "ntp_enabled"}),
        );
        let mut servers_node = text_node("time_ntp_servers", "Servers", json!(ntp_servers))?;
        servers_node.help = Some("Comma-separated NTP hostnames or IPv4 addresses".to_owned());
        servers_node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": "time.configure", "argument": "ntp_servers"}),
        );
        let status_text = ntp_status_text(ntp.configured, ntp.enabled, ntp.runtime.as_deref());
        let sync_section = section_node(
            "time_sync_section",
            "Network time",
            vec![
                ntp_node,
                servers_node,
                read_only_node("time_ntp_status", "Status", json!(status_text))?,
            ],
        )?;
        let apply = apply_node("time_apply", "Apply")?;
        Ok(ViewBuilder::new("System > Date & Time")
            .push(now_section)?
            .push(set_section)?
            .push(sync_section)?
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
            "time.status" => Ok(InvokeResult::query(self.status_json()?)),
            "time.zones" => Ok(InvokeResult::query(json!({"zones": zones::ids()}))),
            "time.configure" => {
                let object = arguments.as_object().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "arguments must be an object")
                })?;
                if object.is_empty() {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "at least one time field is required",
                    ));
                }
                self.ensure_draft(draft)?;
                let clock = self.backend.read_clock()?;
                for (key, value) in object {
                    match key.as_str() {
                        "date" => {
                            let date = value.as_str().ok_or_else(|| {
                                ProtocolError::new(ErrorCode::Validation, "date must be a string")
                            })?;
                            validate_date(date)?;
                            set_draft_field(draft, "date", json!(date));
                            set_draft_field(draft, "clock_edited", json!(true));
                        }
                        "time" => {
                            let time = value.as_str().ok_or_else(|| {
                                ProtocolError::new(ErrorCode::Validation, "time must be a string")
                            })?;
                            validate_time(time)?;
                            set_draft_field(draft, "time", json!(time));
                            set_draft_field(draft, "clock_edited", json!(true));
                        }
                        "timezone" => {
                            let timezone = value.as_str().ok_or_else(|| {
                                ProtocolError::new(
                                    ErrorCode::Validation,
                                    "timezone must be a string",
                                )
                            })?;
                            let state = zone_state(timezone)?;
                            set_draft_field(draft, "timezone", json!(timezone));
                            if !draft
                                .get("clock_edited")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                            {
                                set_draft_field(
                                    draft,
                                    "date",
                                    json!(format_date(clock.unix_seconds, &state)),
                                );
                                set_draft_field(
                                    draft,
                                    "time",
                                    json!(format_time(clock.unix_seconds, &state)),
                                );
                            }
                        }
                        "ntp_enabled" => {
                            let enabled = value.as_bool().ok_or_else(|| {
                                ProtocolError::new(
                                    ErrorCode::Validation,
                                    "ntp_enabled must be a boolean",
                                )
                            })?;
                            set_draft_field(draft, "ntp_enabled", json!(enabled));
                            if enabled
                                && draft
                                    .get("ntp_servers")
                                    .and_then(Value::as_str)
                                    .is_some_and(|servers| servers.trim().is_empty())
                            {
                                set_draft_field(
                                    draft,
                                    "ntp_servers",
                                    json!(DEFAULT_NTP_SERVERS.join(", ")),
                                );
                            }
                        }
                        "ntp_servers" => {
                            let text = value.as_str().ok_or_else(|| {
                                ProtocolError::new(
                                    ErrorCode::Validation,
                                    "ntp_servers must be a string",
                                )
                            })?;
                            let servers = parse_servers(text)?;
                            set_draft_field(draft, "ntp_servers", json!(servers.join(", ")));
                        }
                        other => {
                            return Err(ProtocolError::new(
                                ErrorCode::Validation,
                                format!("unknown time field `{other}`"),
                            ));
                        }
                    }
                }
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown time capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        let timezone = draft.get("timezone").and_then(Value::as_str).unwrap_or("");
        let state = match zone_state(timezone) {
            Ok(state) => Some(state),
            Err(error) => {
                errors.push(ValidationIssue {
                    path: Some("timezone".to_owned()),
                    code: Some("invalid".to_owned()),
                    message: error.message,
                });
                None
            }
        };
        let date = draft.get("date").and_then(Value::as_str).unwrap_or("");
        let time = draft.get("time").and_then(Value::as_str).unwrap_or("");
        if let Err(error) = validate_date(date) {
            errors.push(ValidationIssue {
                path: Some("date".to_owned()),
                code: Some("invalid".to_owned()),
                message: error.message,
            });
        }
        if let Err(error) = validate_time(time) {
            errors.push(ValidationIssue {
                path: Some("time".to_owned()),
                code: Some("invalid".to_owned()),
                message: error.message,
            });
        }
        if let Some(state) = &state
            && validate_date(date).is_ok()
            && validate_time(time).is_ok()
            && let Err(error) = local_to_epoch(state, date, time, timezone)
        {
            errors.push(ValidationIssue {
                path: Some("date".to_owned()),
                code: Some("invalid".to_owned()),
                message: error.message,
            });
        }
        let ntp_enabled = draft
            .get("ntp_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let ntp_servers = draft
            .get("ntp_servers")
            .and_then(Value::as_str)
            .unwrap_or("");
        match parse_servers(ntp_servers) {
            Ok(servers) => {
                if ntp_enabled && servers.is_empty() {
                    errors.push(ValidationIssue {
                        path: Some("ntp_servers".to_owned()),
                        code: Some("required".to_owned()),
                        message: "at least one server is required when network time is enabled"
                            .to_owned(),
                    });
                }
            }
            Err(error) => errors.push(ValidationIssue {
                path: Some("ntp_servers".to_owned()),
                code: Some("invalid".to_owned()),
                message: error.message,
            }),
        }
        if ntp_enabled
            && draft
                .get("clock_edited")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            warnings.push(ValidationIssue {
                path: Some("ntp_enabled".to_owned()),
                code: Some("warning".to_owned()),
                message: "network time is enabled and may overwrite the manual clock setting"
                    .to_owned(),
            });
        }
        Ok(ValidationResult {
            valid: errors.is_empty(),
            errors,
            warnings,
            draft_revision: "draft".to_owned(),
        })
    }

    fn plan(&self, base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let clock = self.backend.read_clock()?;
        let current = self.backend.read_config()?;
        let ntp = self.backend.ntp_status()?;
        let timezone = draft
            .get("timezone")
            .and_then(Value::as_str)
            .ok_or_else(timezone_required)?;
        let state = zone_state(timezone)?;
        let date = draft
            .get("date")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "date is required"))?;
        let time = draft
            .get("time")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "time is required"))?;
        validate_date(date)?;
        validate_time(time)?;
        let ntp_enabled = draft
            .get("ntp_enabled")
            .and_then(Value::as_bool)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "ntp_enabled is required"))?;
        let servers = parse_servers(
            draft
                .get("ntp_servers")
                .and_then(Value::as_str)
                .unwrap_or(""),
        )?;
        if ntp_enabled && servers.is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "at least one server is required when network time is enabled",
            ));
        }
        if ntp_enabled && !ntp.configured {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "sntpd service is not installed",
            ));
        }
        let clock_edited = draft
            .get("clock_edited")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut diff = Vec::new();
        let mut steps = Vec::new();
        let mut targets = Vec::new();
        let mut warnings = Vec::new();

        if timezone != current.timezone {
            diff.push(PlanDiffEntry {
                target: "time.timezone".to_owned(),
                action: "set".to_owned(),
                field: Some("timezone".to_owned()),
                before: Some(json!(current.timezone)),
                after: Some(json!(timezone)),
                sensitive: false,
            });
            steps.push(PlanStep {
                step_id: "time.timezone".to_owned(),
                owner: "raven-module-time".to_owned(),
                target: "time.timezone".to_owned(),
                action: "set".to_owned(),
                field: Some("timezone".to_owned()),
                before: Some(json!(current.timezone)),
                after: Some(json!(timezone)),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec![
                    "file:/etc/localtime".to_owned(),
                    "file:/etc/raven/conf.d/time.toml".to_owned(),
                ],
                depends_on: Vec::new(),
            });
            targets.push("time.timezone".to_owned());
        }
        if ntp_enabled != ntp.enabled {
            diff.push(PlanDiffEntry {
                target: "time.network_time".to_owned(),
                action: "set".to_owned(),
                field: Some("ntp_enabled".to_owned()),
                before: Some(json!(ntp.enabled)),
                after: Some(json!(ntp_enabled)),
                sensitive: false,
            });
            steps.push(PlanStep {
                step_id: "time.network_time".to_owned(),
                owner: "raven-module-time".to_owned(),
                target: "time.network_time".to_owned(),
                action: "set".to_owned(),
                field: Some("ntp_enabled".to_owned()),
                before: Some(json!(ntp.enabled)),
                after: Some(json!(ntp_enabled)),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["service:sntpd".to_owned()],
                depends_on: Vec::new(),
            });
            targets.push("time.network_time".to_owned());
        }
        if servers != current.ntp_servers {
            diff.push(PlanDiffEntry {
                target: "time.ntp_servers".to_owned(),
                action: "set".to_owned(),
                field: Some("ntp_servers".to_owned()),
                before: Some(json!(current.ntp_servers.join(", "))),
                after: Some(json!(servers.join(", "))),
                sensitive: false,
            });
            steps.push(PlanStep {
                step_id: "time.ntp_servers".to_owned(),
                owner: "raven-module-time".to_owned(),
                target: "time.ntp_servers".to_owned(),
                action: "set".to_owned(),
                field: Some("ntp_servers".to_owned()),
                before: Some(json!(current.ntp_servers.join(", "))),
                after: Some(json!(servers.join(", "))),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["file:/etc/services.d/sntpd.toml".to_owned()],
                depends_on: Vec::new(),
            });
            targets.push("time.ntp_servers".to_owned());
        }
        if clock_edited {
            let target = local_to_epoch(&state, date, time, timezone)?;
            let before = base
                .persistent
                .get("date")
                .cloned()
                .zip(base.persistent.get("time").cloned());
            let before_value =
                base.persistent
                    .get("timezone")
                    .and_then(Value::as_str)
                    .map(|old_zone| {
                        let old_date = base
                            .persistent
                            .get("date")
                            .and_then(Value::as_str)
                            .unwrap_or(date);
                        let old_time = base
                            .persistent
                            .get("time")
                            .and_then(Value::as_str)
                            .unwrap_or(time);
                        json!(format!("{old_date} {old_time} ({old_zone})"))
                    });
            let _ = before;
            let after_value = json!(format!("{date} {time} ({timezone})"));
            diff.push(PlanDiffEntry {
                target: "time.clock".to_owned(),
                action: "set".to_owned(),
                field: Some("clock".to_owned()),
                before: before_value,
                after: Some(after_value.clone()),
                sensitive: false,
            });
            steps.push(PlanStep {
                step_id: "time.clock".to_owned(),
                owner: "raven-module-time".to_owned(),
                target: "time.clock".to_owned(),
                action: "set".to_owned(),
                field: Some("clock".to_owned()),
                before: None,
                after: Some(json!({"unix_seconds": target, "local": after_value})),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["clock:realtime".to_owned()],
                depends_on: Vec::new(),
            });
            targets.push("time.clock".to_owned());
        }
        if clock_edited && ntp_enabled {
            warnings.push(
                "network time is enabled and may overwrite the manual clock setting".to_owned(),
            );
        }
        let _ = clock;
        Ok(ModulePlan {
            diff,
            steps,
            targets,
            warnings,
            semantics: TransactionSemantics::Compensating,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        let mut snapshot = self.backend.snapshot()?;
        if let Some(object) = snapshot.as_object_mut() {
            object.insert(
                "restore_clock".to_owned(),
                json!(steps.iter().any(|step| step.target == "time.clock")),
            );
        }
        Ok(snapshot)
    }

    fn apply(
        &mut self,
        draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        let timezone = draft
            .get("timezone")
            .and_then(Value::as_str)
            .ok_or_else(timezone_required)?;
        let state = zone_state(timezone)?;
        let date = draft
            .get("date")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "date is required"))?;
        let time = draft
            .get("time")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "time is required"))?;
        let ntp_enabled = draft
            .get("ntp_enabled")
            .and_then(Value::as_bool)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "ntp_enabled is required"))?;
        let servers = parse_servers(
            draft
                .get("ntp_servers")
                .and_then(Value::as_str)
                .unwrap_or(""),
        )?;
        let config = TimeConfig {
            timezone: timezone.to_owned(),
            ntp_servers: servers,
        };
        let tzif = zones::find(timezone)
            .ok_or_else(|| unknown_timezone(timezone))?
            .bytes;
        self.backend.write_config(&config, ntp_enabled, tzif)?;
        if draft
            .get("clock_edited")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let target = local_to_epoch(&state, date, time, timezone)?;
            self.backend.set_clock(target)?;
            let after = self.backend.read_clock()?;
            if after.unix_seconds < target || after.unix_seconds > target + 3 {
                return Err(ProtocolError::new(
                    ErrorCode::Apply,
                    "clock verification failed after apply",
                ));
            }
        }
        let persisted = self.backend.read_config()?;
        if persisted.timezone != config.timezone || persisted.ntp_servers != config.ntp_servers {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "time configuration verification failed after apply",
            ));
        }
        let ntp_after = self.backend.ntp_status()?;
        if ntp_after.enabled != ntp_enabled {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "network-time verification failed after apply",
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

fn set_draft_field(draft: &mut Value, key: &str, value: Value) {
    if let Some(object) = draft.as_object_mut() {
        object.insert(key.to_owned(), value);
    } else {
        *draft = json!({key: value});
    }
}

fn zone_state(id: &str) -> Result<TzState, ProtocolError> {
    let zone = zones::find(id).ok_or_else(|| unknown_timezone(id))?;
    parse_tzif(zone.bytes, TZLOAD_TZSTRING).map_err(|error| {
        ProtocolError::new(ErrorCode::Unavailable, format!("zone `{id}`: {error:?}"))
    })
}

fn unknown_timezone(id: &str) -> ProtocolError {
    ProtocolError::new(ErrorCode::Validation, format!("unknown timezone `{id}`"))
}

fn timezone_required() -> ProtocolError {
    ProtocolError::new(ErrorCode::Validation, "timezone is required")
}

fn parse_sntpd_args(args: &[String]) -> Vec<String> {
    let mut iter = args.iter();
    if iter.clone().next().is_some_and(|arg| arg == "sntpd") {
        let _ = iter.next();
    }
    iter.cloned().collect()
}

fn sntpd_servers(args: &[String]) -> Vec<String> {
    parse_sntpd_args(args)
}

fn validate_date(date: &str) -> Result<(), ProtocolError> {
    let (year, month, day) = parse_date(date)?;
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("date `{date}` is not a valid calendar date"),
        ));
    }
    Ok(())
}

fn parse_date(date: &str) -> Result<(i32, u32, u32), ProtocolError> {
    let mut parts = date.split('-');
    let year = parts.next().and_then(|part| part.parse::<i32>().ok());
    let month = parts.next().and_then(|part| part.parse::<u32>().ok());
    let day = parts.next().and_then(|part| part.parse::<u32>().ok());
    if parts.next().is_some() {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            "date must use YYYY-MM-DD",
        ));
    }
    match (year, month, day) {
        (Some(year), Some(month), Some(day))
            if date.len() == 10
                && date.as_bytes().get(4) == Some(&b'-')
                && date.as_bytes().get(7) == Some(&b'-')
                && (1..=12).contains(&month)
                && (1..=9999).contains(&year) =>
        {
            Ok((year, month, day))
        }
        _ => Err(ProtocolError::new(
            ErrorCode::Validation,
            "date must use YYYY-MM-DD",
        )),
    }
}

fn validate_time(time: &str) -> Result<(), ProtocolError> {
    let _ = parse_time(time)?;
    Ok(())
}

fn parse_time(time: &str) -> Result<(u32, u32, u32), ProtocolError> {
    let mut parts = time.split(':');
    let hour = parts.next().and_then(|part| part.parse::<u32>().ok());
    let minute = parts.next().and_then(|part| part.parse::<u32>().ok());
    let second = parts.next().and_then(|part| part.parse::<u32>().ok());
    if parts.next().is_some() {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            "time must use HH:MM:SS",
        ));
    }
    match (hour, minute, second) {
        (Some(hour), Some(minute), Some(second))
            if time.len() == 8
                && time.as_bytes().get(2) == Some(&b':')
                && time.as_bytes().get(5) == Some(&b':')
                && hour < 24
                && minute < 60
                && second < 60 =>
        {
            Ok((hour, minute, second))
        }
        _ => Err(ProtocolError::new(
            ErrorCode::Validation,
            "time must use HH:MM:SS",
        )),
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn parts_to_tm(date: &str, time: &str) -> Result<Tm, ProtocolError> {
    let (year, month, day) = parse_date(date)?;
    let (hour, minute, second) = parse_time(time)?;
    Ok(Tm {
        tm_sec: second as i32,
        tm_min: minute as i32,
        tm_hour: hour as i32,
        tm_mday: day as i32,
        tm_mon: (month - 1) as i32,
        tm_year: year - 1900,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: -1,
        tm_gmtoff: 0,
        tm_zone: NO_ZONE,
    })
}

fn local_to_epoch(
    state: &TzState,
    date: &str,
    time: &str,
    timezone: &str,
) -> Result<i64, ProtocolError> {
    validate_date(date)?;
    validate_time(time)?;
    let mut tm = parts_to_tm(date, time)?;
    mktime(state, &mut tm).map_err(|_| {
        ProtocolError::new(
            ErrorCode::Validation,
            format!("local time {date} {time} does not exist in {timezone}"),
        )
    })
}

fn format_date(seconds: i64, state: &TzState) -> String {
    match localtime_r(state, seconds) {
        Ok(tm) => format!(
            "{:04}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday
        ),
        Err(_) => String::new(),
    }
}

fn format_time(seconds: i64, state: &TzState) -> String {
    match localtime_r(state, seconds) {
        Ok(tm) => format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec),
        Err(_) => String::new(),
    }
}

fn format_utc(seconds: i64) -> String {
    match gmtime_r(seconds) {
        Ok(tm) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        ),
        Err(_) => String::new(),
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

fn format_local_date_human(seconds: i64, state: &TzState) -> String {
    let Ok(tm) = localtime_r(state, seconds) else {
        return String::new();
    };
    format!(
        "{}, {:02} {} {:04}",
        weekday_name(tm.tm_wday),
        tm.tm_mday,
        month_name(tm.tm_mon),
        tm.tm_year + 1900
    )
}

fn format_local_time_human(seconds: i64, state: &TzState, timezone: &str) -> String {
    let Ok(tm) = localtime_r(state, seconds) else {
        return String::new();
    };
    let abbreviation = std::str::from_utf8(state.abbr(tm.tm_zone)).unwrap_or("");
    let offset = format_offset(tm.tm_gmtoff);
    let zone_label = if abbreviation.is_empty() {
        timezone.to_owned()
    } else {
        format!("{abbreviation} ({offset})")
    };
    format!(
        "{:02}:{:02}:{:02} {zone_label}",
        tm.tm_hour, tm.tm_min, tm.tm_sec
    )
}

fn format_local_human(seconds: i64, state: &TzState, timezone: &str) -> String {
    let date = format_local_date_human(seconds, state);
    let time = format_local_time_human(seconds, state, timezone);
    if date.is_empty() || time.is_empty() {
        String::new()
    } else {
        format!("{date}, {time}")
    }
}

fn weekday_name(day: i32) -> &'static str {
    [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ]
    .get(day.rem_euclid(7) as usize)
    .copied()
    .unwrap_or("")
}

fn month_name(month: i32) -> &'static str {
    [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ]
    .get(month.rem_euclid(12) as usize)
    .copied()
    .unwrap_or("")
}

fn format_offset(offset: i64) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let absolute = offset.unsigned_abs();
    let hours = absolute / 3600;
    let minutes = (absolute % 3600) / 60;
    format!("UTC{sign}{hours:02}:{minutes:02}")
}

fn ntp_status_text(configured: bool, enabled: bool, runtime: Option<&str>) -> String {
    if !configured {
        return "Not installed".to_owned();
    }
    if !enabled {
        return "Disabled".to_owned();
    }
    match runtime {
        Some("running") => "Running".to_owned(),
        Some("starting") => "Starting".to_owned(),
        Some("restarting") => "Restarting".to_owned(),
        Some("stopped") => "Stopped".to_owned(),
        Some(other) => format!("Enabled ({other})"),
        None => "Enabled".to_owned(),
    }
}

fn parse_servers(text: &str) -> Result<Vec<String>, ProtocolError> {
    let values: Vec<&str> = text
        .split(|character: char| character == ',' || character.is_whitespace())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect();
    if values.len() > MAX_NTP_SERVERS {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("at most {MAX_NTP_SERVERS} NTP servers are supported"),
        ));
    }
    let mut servers = Vec::new();
    for value in values {
        if !valid_ntp_server(value) {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("invalid NTP server `{value}`"),
            ));
        }
        let value = value.to_owned();
        if !servers.contains(&value) {
            servers.push(value);
        }
    }
    Ok(servers)
}

fn valid_ntp_server(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    if value.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    value.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

fn revision_for(config: &TimeConfig, ntp_enabled: bool) -> String {
    let text = format!(
        "{}:{}:{:?}",
        config.timezone, ntp_enabled, config.ntp_servers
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

fn validate_unix_seconds(seconds: i64) -> Result<(), ProtocolError> {
    if !(0..=MAX_UNIX_SECONDS).contains(&seconds) {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("unix_seconds must be between 0 and {MAX_UNIX_SECONDS}"),
        ));
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8], code: ErrorCode) -> Result<(), ProtocolError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| {
            ProtocolError::new(code, format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("time");
    let temp = path.with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
    let result = (|| -> Result<(), ProtocolError> {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        let _ = fs::remove_file(&temp);
        let mut file = options.open(&temp).map_err(|error| {
            ProtocolError::new(code, format!("cannot create {}: {error}", temp.display()))
        })?;
        file.write_all(bytes).map_err(|error| {
            ProtocolError::new(code, format!("cannot write {}: {error}", temp.display()))
        })?;
        file.sync_all().map_err(|error| {
            ProtocolError::new(code, format!("cannot sync {}: {error}", temp.display()))
        })?;
        drop(file);
        fs::rename(&temp, path).map_err(|error| {
            ProtocolError::new(code, format!("cannot replace {}: {error}", path.display()))
        })?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = File::open(parent).and_then(|dir| dir.sync_all());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, ProtocolError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ProtocolError::new(
            ErrorCode::Unavailable,
            format!("cannot read {}: {error}", path.display()),
        )),
    }
}

fn read_optional_text(path: &Path) -> Result<Option<String>, ProtocolError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ProtocolError::new(
            ErrorCode::Unavailable,
            format!("cannot read {}: {error}", path.display()),
        )),
    }
}

fn restore_optional_text(path: &Path, value: Option<&Value>) -> Result<(), ProtocolError> {
    match value {
        Some(Value::String(text)) => write_atomic(path, text.as_bytes(), ErrorCode::Rollback),
        Some(Value::Null) | None => remove_if_present(path),
        Some(_) => Err(ProtocolError::new(
            ErrorCode::Rollback,
            format!("invalid snapshot for {}", path.display()),
        )),
    }
}

fn remove_if_present(path: &Path) -> Result<(), ProtocolError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ProtocolError::new(
            ErrorCode::Rollback,
            format!("cannot remove {}: {error}", path.display()),
        )),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(HEX[(byte >> 4) as usize] as char);
        text.push(HEX[(byte & 0x0f) as usize] as char);
    }
    text
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let digits = text.as_bytes();
    let mut bytes = Vec::with_capacity(digits.len() / 2);
    let value = |digit: u8| -> Option<u8> {
        match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            b'A'..=b'F' => Some(digit - b'A' + 10),
            _ => None,
        }
    };
    for pair in digits.chunks_exact(2) {
        bytes.push((value(pair[0])? << 4) | value(pair[1])?);
    }
    Some(bytes)
}

#[cfg(test)]
#[path = "module_ut.rs"]
mod tests;
