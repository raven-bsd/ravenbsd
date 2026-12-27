// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Shared Network class module: persistent `/etc/raven/conf.d/network.toml` configuration with
//! per-interface addressing, live `net:` observation and live `wlan:manage` Wi-Fi control.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use raven_config::{
    ConfigLoader, DEFAULT_WIRED_INTERFACE, InterfaceConfig as ConfigInterface, NETWORK_DROP_IN,
    NetworkConfig, NetworkMode, StaticNetwork, network_from_node, validate_hostname,
    validate_interface_name,
};
use raven_setup::catalog::{
    CapabilityDescriptor, CapabilityKind, ClassDescriptor, ConfirmedCommitDescriptor,
};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{
    BINDING_EXTENSION, DELETE_EXTENSION, DIALOG_CANCEL_EXTENSION, IMMEDIATE_ACTION_EXTENSION,
    INLINE_ACTION_EXTENSION, OPTIONS_EXTENSION, SELECTION_EXTENSION, TONE_EXTENSION, action_node,
    apply_node, section_node, view_node,
};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View, ViewNode, ViewNodeKind,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::live::{LiveState, read_state};
use super::manifest::manifest;
use super::wifi::{self, WifiStatus};

const WIRELESS_INTERFACE: &str = "wlan0";
const PAGE_INTERFACES: &str = "interfaces";
const PAGE_WIFI: &str = "wifi";
const PAGE_DNS: &str = "dns";
const PAGE_ROUTING: &str = "routing";
const PAGE_MPTCP: &str = "mptcp";
const CAP_CONFIG: &str = "network.config";
const CAP_CONFIGURE: &str = "network.configure";
const CAP_WIFI_STATUS: &str = "network.wifi.status";
const CAP_WIFI_SCAN: &str = "network.wifi.scan";
const CAP_WIFI_SELECT: &str = "network.wifi.select";
const CAP_WIFI_CONFIGURE: &str = "network.wifi.configure";
const CAP_WIFI_CONNECT: &str = "network.wifi.connect";
const CAP_WIFI_CANCEL: &str = "network.wifi.cancel";
const CAP_WIFI_DISCONNECT: &str = "network.wifi.disconnect";
const CAP_WIFI_RECONNECT: &str = "network.wifi.reconnect";
const CAP_WIFI_FORGET: &str = "network.wifi.forget";
const CAP_WIFI_REFRESH: &str = "network.wifi.refresh";
const CAP_WIFI_COUNTRY_SAVE: &str = "network.wifi.country";
const WIFI_COUNTRY_PATH: &str = "etc/raven/wifi-country";
const BOOT_APPLY_NOTE: &str =
    "Interface, DNS, routing, MPTCP and Wi-Fi country changes are written below /etc/raven and take effect at the next boot.";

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
    /// Observe live interfaces and routes.
    fn live_state(&self) -> Result<LiveState, ProtocolError> {
        Ok(LiveState::unavailable(
            "live network status is unavailable in this backend",
        ))
    }
    /// Observe the Wi-Fi station.
    fn wifi_status(&self) -> Result<WifiStatus, ProtocolError> {
        Ok(WifiStatus::unavailable("Wi-Fi is unavailable"))
    }
    /// Read the configured regulatory country file, when present.
    fn wifi_country(&self) -> Option<String> {
        None
    }
    /// Persist the regulatory country; `None` removes the override.
    fn wifi_set_country(&self, _country: Option<&str>) -> Result<(), ProtocolError> {
        Err(unsupported_backend())
    }
    /// Start a Wi-Fi scan.
    fn wifi_scan(&self) -> Result<(), ProtocolError> {
        Err(unsupported_backend())
    }
    /// Connect to one scanned network.
    fn wifi_connect(
        &self,
        _ssid: &[u8],
        _passphrase: &str,
        _frequency: Option<u16>,
    ) -> Result<(), ProtocolError> {
        Err(unsupported_backend())
    }
    /// Disconnect while retaining the derived key in memory.
    fn wifi_disconnect(&self) -> Result<(), ProtocolError> {
        Err(unsupported_backend())
    }
    /// Reconnect using the retained profile.
    fn wifi_reconnect(&self) -> Result<(), ProtocolError> {
        Err(unsupported_backend())
    }
    /// Forget one saved profile, or the current profile when `ssid` is `None`.
    fn wifi_forget(&self, _ssid: Option<&[u8]>) -> Result<(), ProtocolError> {
        Err(unsupported_backend())
    }
}

fn unsupported_backend() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::Unsupported,
        "live Wi-Fi control is unavailable in this backend",
    )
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

    fn wifi_country_path(&self) -> PathBuf {
        self.root.join(WIFI_COUNTRY_PATH)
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
        let drop_in = match std::fs::read_to_string(self.drop_in_path()) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("cannot read network drop-in: {error}"),
                ));
            }
        };
        let wifi_country = match std::fs::read_to_string(self.wifi_country_path()) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("cannot read Wi-Fi country: {error}"),
                ));
            }
        };
        Ok(json!({"drop_in": drop_in, "wifi_country": wifi_country}))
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
                write_atomic(&path, text)?;
            }
            Some(Value::Null) => match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(ProtocolError::new(
                        ErrorCode::Rollback,
                        format!("cannot remove network drop-in: {error}"),
                    ));
                }
            },
            _ => {
                return Err(ProtocolError::new(
                    ErrorCode::Rollback,
                    "missing network drop-in snapshot",
                ));
            }
        }
        if let Some(country) = snapshot.get("wifi_country") {
            match country {
                Value::String(text) => write_country_file(&self.wifi_country_path(), text)
                    .map_err(|error| ProtocolError::new(ErrorCode::Rollback, error.message))?,
                Value::Null => match std::fs::remove_file(self.wifi_country_path()) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(ProtocolError::new(
                            ErrorCode::Rollback,
                            format!("cannot remove Wi-Fi country: {error}"),
                        ));
                    }
                },
                _ => {
                    return Err(ProtocolError::new(
                        ErrorCode::Rollback,
                        "invalid Wi-Fi country snapshot",
                    ));
                }
            }
        }
        Ok(())
    }

    fn live_state(&self) -> Result<LiveState, ProtocolError> {
        Ok(read_state())
    }

    fn wifi_status(&self) -> Result<WifiStatus, ProtocolError> {
        Ok(wifi::status())
    }

    fn wifi_country(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.wifi_country_path()).ok()?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.len() > 32 || trimmed.bytes().any(|byte| byte.is_ascii_control()) {
            return Some("invalid".to_owned());
        }
        Some(trimmed.to_owned())
    }

    fn wifi_set_country(&self, country: Option<&str>) -> Result<(), ProtocolError> {
        let path = self.wifi_country_path();
        let country = match country {
            Some(country) => normalize_wifi_country(country)?,
            None => None,
        };
        match country {
            Some(country) => write_country_file(&path, &format!("{country}\n")),
            None => match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(ProtocolError::new(
                    ErrorCode::Apply,
                    format!("cannot remove Wi-Fi country: {error}"),
                )),
            },
        }
    }

    fn wifi_scan(&self) -> Result<(), ProtocolError> {
        wifi::scan()
    }

    fn wifi_connect(
        &self,
        ssid: &[u8],
        passphrase: &str,
        frequency: Option<u16>,
    ) -> Result<(), ProtocolError> {
        wifi::connect(ssid, passphrase, frequency)
    }

    fn wifi_disconnect(&self) -> Result<(), ProtocolError> {
        wifi::disconnect()
    }

    fn wifi_reconnect(&self) -> Result<(), ProtocolError> {
        wifi::reconnect()
    }

    fn wifi_forget(&self, ssid: Option<&[u8]>) -> Result<(), ProtocolError> {
        wifi::forget(ssid)
    }
}

fn write_country_file(path: &Path, text: &str) -> Result<(), ProtocolError> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Apply,
                format!("cannot create {}: {error}", parent.display()),
            )
        })?;
    }
    let temp = path.with_file_name(format!(".wifi-country.tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    let result = (|| -> Result<(), ProtocolError> {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o644)
            .open(&temp)
            .map_err(|error| {
                ProtocolError::new(ErrorCode::Apply, format!("country temp: {error}"))
            })?;
        file.write_all(text.as_bytes()).map_err(|error| {
            ProtocolError::new(ErrorCode::Apply, format!("country write: {error}"))
        })?;
        file.sync_all().map_err(|error| {
            ProtocolError::new(ErrorCode::Apply, format!("country sync: {error}"))
        })?;
        file.set_permissions(std::fs::Permissions::from_mode(0o644))
            .map_err(|error| {
                ProtocolError::new(ErrorCode::Apply, format!("country mode: {error}"))
            })?;
        drop(file);
        std::fs::rename(&temp, path).map_err(|error| {
            ProtocolError::new(ErrorCode::Apply, format!("country rename: {error}"))
        })?;
        if let Some(parent) = path.parent() {
            let directory = std::fs::File::open(parent).map_err(|error| {
                ProtocolError::new(ErrorCode::Apply, format!("country directory: {error}"))
            })?;
            directory.sync_all().map_err(|error| {
                ProtocolError::new(ErrorCode::Apply, format!("country directory sync: {error}"))
            })?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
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

fn mode_name(mode: NetworkMode) -> &'static str {
    match mode {
        NetworkMode::Dhcp => "dhcp",
        NetworkMode::Static => "static",
    }
}

fn parse_mode(value: &str) -> Result<NetworkMode, ProtocolError> {
    match value {
        "dhcp" => Ok(NetworkMode::Dhcp),
        "static" => Ok(NetworkMode::Static),
        other => Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("unknown network mode `{other}`"),
        )),
    }
}

fn interface_to_json(interface: Option<&ConfigInterface>) -> Value {
    let mode = interface.map_or(NetworkMode::Dhcp, |interface| interface.mode);
    let static_network = interface.and_then(|interface| interface.static_network.as_ref());
    json!({
        "mode": mode_name(mode),
        "address": static_network.map(|network| network.address.to_string()),
        "prefix": static_network.map_or(24, |network| network.prefix),
        "gateway": static_network.and_then(|network| network.gateway).map(|gateway| gateway.to_string()),
        "dns": static_network.map(|network| network.dns.iter().map(ToString::to_string).collect::<Vec<_>>()).unwrap_or_default(),
    })
}

fn config_to_json(config: &NetworkConfig) -> Value {
    let mut interfaces = Map::new();
    for name in [DEFAULT_WIRED_INTERFACE, WIRELESS_INTERFACE] {
        interfaces.insert(name.to_owned(), interface_to_json(config.interface(name)));
    }
    for (name, interface) in &config.interfaces {
        interfaces.insert(name.clone(), interface_to_json(Some(interface)));
    }
    json!({
        "hostname": config.hostname.clone(),
        "mptcp": config.mptcp,
        "interfaces": Value::Object(interfaces),
    })
}

fn parse_ipv4_field(value: &Value, field: &str) -> Result<Option<Ipv4Addr>, ProtocolError> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) if text.trim().is_empty() => Ok(None),
        Value::String(text) => text.parse::<Ipv4Addr>().map(Some).map_err(|_| {
            ProtocolError::new(ErrorCode::Validation, format!("invalid {field} address"))
        }),
        _ => Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("{field} must be a string"),
        )),
    }
}

fn parse_dns_field(value: &Value) -> Result<Vec<Ipv4Addr>, ProtocolError> {
    let parse = |text: &str| {
        text.trim().parse::<Ipv4Addr>().map_err(|_| {
            ProtocolError::new(ErrorCode::Validation, "invalid DNS address")
        })
    };
    match value {
        Value::Null => Ok(Vec::new()),
        Value::String(text) => {
            let mut servers = Vec::new();
            for entry in text.split(|character: char| character == ',' || character.is_whitespace()) {
                let entry = entry.trim();
                if !entry.is_empty() {
                    servers.push(parse(entry)?);
                }
            }
            Ok(servers)
        }
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "DNS entries must be strings")
                })
                .and_then(parse)
            })
            .collect(),
        _ => Err(ProtocolError::new(
            ErrorCode::Validation,
            "DNS servers must be a string or array of strings",
        )),
    }
}

fn normalize_wifi_country(text: &str) -> Result<Option<String>, ProtocolError> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let bytes = text.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_uppercase() || !bytes[1].is_ascii_uppercase() {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            "Wi-Fi country must start with a two-letter uppercase ISO code",
        ));
    }
    if bytes.len() == 2 {
        return Ok(Some(text.to_owned()));
    }
    if !(4..=6).contains(&bytes.len()) || bytes[2] != b' ' {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            "Wi-Fi country must be an uppercase ISO code, optionally followed by a space and a 0–999 revision",
        ));
    }
    if !bytes[3..].iter().all(u8::is_ascii_digit) {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            "Wi-Fi country revision must be digits only",
        ));
    }
    let revision = text[3..].parse::<u16>().map_err(|_| {
        ProtocolError::new(
            ErrorCode::Validation,
            "Wi-Fi country revision must be between 0 and 999",
        )
    })?;
    if revision > 999 {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            "Wi-Fi country revision must be between 0 and 999",
        ));
    }
    Ok(Some(format!("{} {revision}", &text[..2])))
}

fn is_ephemeral_key(key: &str) -> bool {
    key.starts_with("wifi_")
}

fn json_to_config(value: &Value) -> Result<NetworkConfig, ProtocolError> {
    let object = value.as_object().ok_or_else(|| {
        ProtocolError::new(
            ErrorCode::Validation,
            "network configuration must be an object",
        )
    })?;
    for key in object.keys() {
        if !matches!(key.as_str(), "mode" | "hostname" | "mptcp" | "address" | "prefix" | "gateway" | "dns" | "interfaces")
            && !is_ephemeral_key(key)
        {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unknown network configuration field `{key}`"),
            ));
        }
    }
    let legacy_fields = ["mode", "address", "prefix", "gateway", "dns"]
        .iter()
        .any(|key| object.contains_key(*key));
    let hostname = match object.get("hostname") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if name.is_empty() => None,
        Some(Value::String(name)) => {
            validate_hostname(name)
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
    let mut interfaces = BTreeMap::new();
    if let Some(value) = object.get("interfaces") {
        let table = value.as_object().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Validation, "interfaces must be an object")
        })?;
        for (name, value) in table {
            validate_interface_name(name)
                .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
            let interface = value.as_object().ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Validation,
                    format!("interface `{name}` configuration must be an object"),
                )
            })?;
            for key in interface.keys() {
                if !matches!(key.as_str(), "mode" | "address" | "prefix" | "gateway" | "dns") {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("unknown interface configuration field `{name}.{key}`"),
                    ));
                }
            }
            let mode = match interface.get("mode") {
                Some(Value::String(mode)) => parse_mode(mode)?,
                Some(_) => {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("interface `{name}` mode must be a string"),
                    ));
                }
                None => {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("interface `{name}` mode is required"),
                    ));
                }
            };
            let address = interface
                .get("address")
                .map(|value| parse_ipv4_field(value, "static"))
                .transpose()?
                .flatten();
            let prefix = match interface.get("prefix") {
                None | Some(Value::Null) => None,
                Some(value) => {
                    let number = value.as_u64().ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            "static prefix must be an integer",
                        )
                    })?;
                    let prefix = u8::try_from(number).map_err(|_| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            "static prefix must be between 0 and 32",
                        )
                    })?;
                    if prefix > 32 {
                        return Err(ProtocolError::new(
                            ErrorCode::Validation,
                            "static prefix must be between 0 and 32",
                        ));
                    }
                    Some(prefix)
                }
            };
            let gateway = interface
                .get("gateway")
                .map(|value| parse_ipv4_field(value, "gateway"))
                .transpose()?
                .flatten();
            let dns = interface
                .get("dns")
                .map(parse_dns_field)
                .transpose()?
                .unwrap_or_default();
            let static_network = if let Some(address) = address {
                let prefix = prefix.unwrap_or(24);
                Some(StaticNetwork {
                    address,
                    prefix,
                    gateway,
                    dns,
                })
            } else {
                if mode == NetworkMode::Static {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "static address is required",
                    ));
                }
                None
            };
            interfaces.insert(
                name.clone(),
                ConfigInterface {
                    mode,
                    static_network,
                },
            );
        }
    }
    if legacy_fields {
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
        if interfaces.contains_key(DEFAULT_WIRED_INTERFACE) {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!(
                    "legacy fields conflict with `interfaces.{DEFAULT_WIRED_INTERFACE}`"
                ),
            ));
        }
        let address = object
            .get("address")
            .map(|value| parse_ipv4_field(value, "static"))
            .transpose()?
            .flatten();
        let prefix = match object.get("prefix") {
            None | Some(Value::Null) => None,
            Some(value) => value.as_u64().and_then(|value| u8::try_from(value).ok()),
        };
        let gateway = object
            .get("gateway")
            .map(|value| parse_ipv4_field(value, "gateway"))
            .transpose()?
            .flatten();
        let dns = object
            .get("dns")
            .map(parse_dns_field)
            .transpose()?
            .unwrap_or_default();
        let static_network = if let Some(address) = address {
            Some(StaticNetwork {
                address,
                prefix: prefix.ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "static prefix is required")
                })?,
                gateway,
                dns,
            })
        } else {
            if mode == NetworkMode::Static {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    "static address is required",
                ));
            }
            None
        };
        interfaces.insert(
            DEFAULT_WIRED_INTERFACE.to_owned(),
            ConfigInterface {
                mode,
                static_network,
            },
        );
    }
    let config = NetworkConfig {
        mptcp,
        hostname,
        interfaces,
    };
    config
        .validate()
        .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
    Ok(config)
}

fn reattach_ephemeral(draft: &Value, canonical: &mut Value) {
    let (Some(draft), Some(canonical)) = (draft.as_object(), canonical.as_object_mut()) else {
        return;
    };
    for (key, value) in draft {
        if is_ephemeral_key(key) {
            canonical.insert(key.clone(), value.clone());
        }
    }
}

/// Network module implementation.
pub struct NetworkModule {
    backend: Box<dyn NetworkBackend>,
    /// A passphrase staged by a dialog field invocation. Never serialized into drafts or plans.
    staged_passphrase: RefCell<Option<Zeroizing<String>>>,
}

impl NetworkModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl NetworkBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
            staged_passphrase: RefCell::new(None),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveNetworkBackend::new())
    }

    fn clear_passphrase(&self) {
        self.staged_passphrase.borrow_mut().take();
    }

    fn draft_country_target(&self, draft: &Value) -> Result<Option<Option<String>>, ProtocolError> {
        let Some(value) = draft
            .as_object()
            .and_then(|object| object.get("wifi_country_input"))
        else {
            return Ok(None);
        };
        let text = value.as_str().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Validation, "Wi-Fi country must be a string")
        })?;
        Ok(Some(normalize_wifi_country(text)?))
    }

    fn empty_args_schema() -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn mutation(id: &str, summary: &str, schema: Value) -> CapabilityDescriptor {
        CapabilityDescriptor {
            id: id.to_owned(),
            kind: CapabilityKind::Mutation,
            summary: summary.to_owned(),
            schema,
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        }
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let config = CapabilityDescriptor {
            id: CAP_CONFIG.to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show the persistent per-interface network configuration".to_owned(),
            schema: Self::empty_args_schema(),
            semantics: None,
            confirmed_commit: None,
        };
        let wifi_status = CapabilityDescriptor {
            id: CAP_WIFI_STATUS.to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show live Wi-Fi station state and scan results".to_owned(),
            schema: Self::empty_args_schema(),
            semantics: None,
            confirmed_commit: None,
        };
        let configure = CapabilityDescriptor {
            id: CAP_CONFIGURE.to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Update the shared persistent network configuration draft".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "hostname": {"type": "string", "maxLength": 64},
                    "mptcp": {"type": "boolean"},
                    "interface": {"type": "string", "minLength": 1, "maxLength": 16},
                    "mode": {"type": "string", "enum": ["dhcp", "static"]},
                    "address": {"type": "string", "maxLength": 15},
                    "prefix": {"type": "integer", "minimum": 0, "maximum": 32},
                    "gateway": {"type": "string", "maxLength": 15},
                    "dns": {"type": ["array", "string"], "items": {"type": "string"}},
                    "country": {"type": "string", "maxLength": 32}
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
        let wifi_select = Self::mutation(
            CAP_WIFI_SELECT,
            "Select a scanned Wi-Fi network and open its connection dialog",
            json!({
                "type": "object",
                "properties": {"network": {"type": "string", "minLength": 1, "maxLength": 512}},
                "required": ["network"],
                "additionalProperties": false
            }),
        );
        let wifi_configure = Self::mutation(
            CAP_WIFI_CONFIGURE,
            "Stage a one-use WPA2 passphrase for the selected network",
            json!({
                "type": "object",
                "properties": {
                    "passphrase": {"type": "string", "minLength": 8, "maxLength": 63}
                },
                "required": ["passphrase"],
                "additionalProperties": false
            }),
        );
        let builder = DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page(PAGE_INTERFACES, "Interfaces", 10)?
            .page(PAGE_WIFI, "Wi-Fi", 20)?
            .page(PAGE_DNS, "DNS", 30)?
            .page(PAGE_ROUTING, "Routing", 40)?
            .page(PAGE_MPTCP, "MPTCP", 50)?
            .capability(config)?
            .capability(configure)?
            .capability(wifi_status)?
            .capability(wifi_select)?
            .capability(wifi_configure)?
            .capability(Self::mutation(
                CAP_WIFI_SCAN,
                "Start a passive Wi-Fi scan",
                Self::empty_args_schema(),
            ))?
            .capability(Self::mutation(
                CAP_WIFI_CONNECT,
                "Connect the station to the selected network",
                Self::empty_args_schema(),
            ))?
            .capability(Self::mutation(
                CAP_WIFI_CANCEL,
                "Close the Wi-Fi connection dialog and discard the staged passphrase",
                Self::empty_args_schema(),
            ))?
            .capability(Self::mutation(
                CAP_WIFI_DISCONNECT,
                "Disconnect the current Wi-Fi station",
                Self::empty_args_schema(),
            ))?
            .capability(Self::mutation(
                CAP_WIFI_RECONNECT,
                "Reconnect using the retained Wi-Fi profile",
                Self::empty_args_schema(),
            ))?
            .capability(Self::mutation(
                CAP_WIFI_FORGET,
                "Forget one saved Wi-Fi profile or the current profile",
                json!({
                    "type": "object",
                    "properties": {"network": {"type": "string", "minLength": 1, "maxLength": 512}},
                    "additionalProperties": false
                }),
            ))?
            .capability(Self::mutation(
                CAP_WIFI_REFRESH,
                "Refresh the Wi-Fi page status and scan results",
                Self::empty_args_schema(),
            ))?
            .capability(Self::mutation(
                CAP_WIFI_COUNTRY_SAVE,
                "Save the Wi-Fi regulatory country for the next boot",
                Self::empty_args_schema(),
            ))?;
        Ok(builder.supports_confirmed_commit(true).build())
    }

    fn current_json(&self) -> Result<Value, ProtocolError> {
        Ok(config_to_json(&self.backend.read_config()?))
    }

    fn live_or_unavailable(&self) -> LiveState {
        self.backend
            .live_state()
            .unwrap_or_else(|error| LiveState::unavailable(error.message))
    }

    fn wifi_or_unavailable(&self) -> WifiStatus {
        self.backend
            .wifi_status()
            .unwrap_or_else(|error| WifiStatus::unavailable(error.message))
    }

    fn interface_names(config: &NetworkConfig, live: &LiveState) -> Vec<String> {
        let mut names = Vec::new();
        for name in [DEFAULT_WIRED_INTERFACE, WIRELESS_INTERFACE] {
            names.push(name.to_owned());
        }
        let mut extra = BTreeSet::new();
        for name in config.interfaces.keys() {
            extra.insert(name.clone());
        }
        for interface in &live.interfaces {
            if !interface.loopback {
                extra.insert(interface.name.clone());
            }
        }
        for name in extra {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    fn wifi_ephemeral(draft: &Value) -> &Map<String, Value> {
        static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
        match draft.as_object() {
            Some(object) => object,
            None => EMPTY.get_or_init(Map::new),
        }
    }

    fn add_wifi_actions(
        &self,
        draft: &Value,
        wifi: &WifiStatus,
        actions: &mut Vec<ViewNode>,
    ) -> Result<(), ProtocolError> {
        if wifi.can_scan() {
            actions.push(immediate_action_node(
                "network_wifi_scan",
                "Scan for networks",
                CAP_WIFI_SCAN,
            )?);
        }
        if matches!(
            wifi.state.as_str(),
            "scanning" | "associating" | "authenticating" | "connected" | "failed"
        ) {
            actions.push(immediate_action_node(
                "network_wifi_disconnect",
                "Disconnect",
                CAP_WIFI_DISCONNECT,
            )?);
        }
        if matches!(wifi.state.as_str(), "connected" | "failed")
            || (wifi.state == "idle" && wifi.current_ssid.is_some())
        {
            actions.push(immediate_action_node(
                "network_wifi_reconnect",
                "Reconnect",
                CAP_WIFI_RECONNECT,
            )?);
        }
        if wifi.current_ssid.is_some()
            || matches!(
                wifi.state.as_str(),
                "associating" | "authenticating" | "connected" | "failed"
            )
            || Self::wifi_ephemeral(draft).contains_key("wifi_active_ssid")
        {
            actions.push(immediate_action_node(
                "network_wifi_forget",
                "Forget network",
                CAP_WIFI_FORGET,
            )?);
        }
        actions.push(immediate_action_node(
            "network_wifi_country_save",
            "Save country",
            CAP_WIFI_COUNTRY_SAVE,
        )?);
        actions.push(immediate_action_node(
            "network_wifi_refresh",
            "Refresh",
            CAP_WIFI_REFRESH,
        )?);
        Ok(())
    }

    fn wifi_view(&self, draft: &Value, live: &LiveState) -> Result<View, ProtocolError> {
        let wifi = self.wifi_or_unavailable();
        let country = self.backend.wifi_country();
        let mut nodes = Vec::new();
        if !wifi.available {
            let detail = wifi
                .detail
                .clone()
                .unwrap_or_else(|| "Wi-Fi is unavailable".to_owned());
            let mut help = view_node("network_wifi_unavailable", ViewNodeKind::Help)?;
            help.help = Some(detail);
            nodes.push(section_node(
                "network_wifi_section",
                "Wi-Fi",
                vec![help],
            )?);
            return Ok(ViewBuilder::new("Network").push(nodes.remove(0))?.build());
        }
        let ephemeral = Self::wifi_ephemeral(draft);
        let country_input = draft
            .as_object()
            .and_then(|object| object.get("wifi_country_input"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| country.clone().unwrap_or_default());
        let current_label = wifi
            .current_ssid
            .as_deref()
            .map(wifi::display_ssid)
            .or_else(|| {
                ephemeral
                    .get("wifi_active_ssid")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        let (state_text, state_tone) = wifi_state_text(&wifi.state);
        let mut status_children = vec![read_only_node(
            "network_wifi_state",
            "State",
            state_text,
            state_tone,
        )?];
        if let (Some(channel), Some(frequency)) = (wifi.channel, wifi.frequency_mhz) {
            status_children.push(read_only_node(
                "network_wifi_channel",
                "Channel",
                format!("ch {channel} · {frequency} MHz"),
                None,
            )?);
        }
        if let Some(active) = current_label.as_deref()
            && (wifi.current_ssid.is_some()
                || matches!(
                    wifi.state.as_str(),
                    "associating" | "authenticating" | "connected" | "failed"
                ))
        {
            status_children.push(read_only_node(
                "network_wifi_network",
                "Network",
                active,
                None,
            )?);
        }
        let mut country_node = view_node("network_wifi_country", ViewNodeKind::Text)?;
        country_node.label = Some("Country".to_owned());
        country_node.value = Some(json!(country_input));
        country_node.help = Some(
            "Uppercase ISO country code with optional firmware revision, e.g. US or US 0. Empty uses the firmware default. Saved below /etc/raven and applied at the next boot."
                .to_owned(),
        );
        country_node.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": CAP_CONFIGURE, "argument": "country"}),
        );
        status_children.push(country_node);
        if let Some(interface) = live.interface(WIRELESS_INTERFACE) {
            status_children.push(read_only_node(
                "network_wifi_interface",
                "Interface",
                format!(
                    "{WIRELESS_INTERFACE} · {} · {}",
                    interface.address_text(),
                    interface.state_text()
                ),
                None,
            )?);
        } else {
            status_children.push(read_only_node(
                "network_wifi_interface",
                "Interface",
                format!("{WIRELESS_INTERFACE} is not attached"),
                Some("muted"),
            )?);
        }
        if wifi.state == "rf_disabled" {
            let mut help = view_node("network_wifi_radio_help", ViewNodeKind::Help)?;
            help.help = Some(
                "The radio is not active yet. Run Scan to activate it, and configure the regulatory country if the controller rejects activation."
                    .to_owned(),
            );
            status_children.push(help);
        } else if wifi.state == "failed" {
            let mut help = view_node("network_wifi_failed_help", ViewNodeKind::Help)?;
            help.help = Some(
                "Authentication failed or the signal was lost. Use Forget network to remove the saved profile for this network, then scan and connect again with a fresh passphrase, or Reconnect to retry with the retained key."
                    .to_owned(),
            );
            status_children.push(help);
        }
        nodes.push(section_node(
            "network_wifi_status_section",
            "Wi-Fi status",
            status_children,
        )?);

        let mut actions = Vec::new();
        self.add_wifi_actions(draft, &wifi, &mut actions)?;
        let action_section = section_node("network_wifi_actions_section", "Actions", actions)?;
        nodes.push(action_section);

        if !wifi.saved_networks.is_empty() {
            let mut rows = vec![json!(["Network", "State"])];
            for ssid in &wifi.saved_networks {
                let label = wifi::display_ssid(ssid);
                let state_label = if wifi.state == "connected"
                    && wifi.current_ssid.as_ref() == Some(ssid)
                {
                    "Connected"
                } else if wifi.state == "idle" && wifi.current_ssid.as_ref() == Some(ssid) {
                    "Selected"
                } else {
                    "Saved"
                };
                rows.push(json!([label, state_label]));
            }
            let mut table = view_node("network_wifi_saved", ViewNodeKind::Table)?;
            table.label = Some("Saved networks".to_owned());
            table.value = Some(Value::Array(rows));
            table.help = Some(
                "Saved profiles reconnect automatically at boot to the strongest visible saved network. Press Del to forget the selected saved profile."
                    .to_owned(),
            );
            table.extensions.insert(
                SELECTION_EXTENSION.to_owned(),
                json!({
                    "argument": "network",
                    "key_column": 0,
                    "selected": "",
                    "ephemeral": true
                }),
            );
            table.extensions.insert(
                DELETE_EXTENSION.to_owned(),
                json!({"capability": CAP_WIFI_FORGET, "argument": "network"}),
            );
            nodes.push(section_node(
                "network_wifi_saved_section",
                "Saved networks",
                vec![table],
            )?);
        }

        let mut scan_children = Vec::new();
        if wifi.state == "scanning" {
            let mut help = view_node("network_wifi_scanning", ViewNodeKind::Help)?;
            help.help = Some("Scanning for networks… Select Refresh to update the results.".to_owned());
            scan_children.push(help);
        } else if wifi.networks.is_empty() {
            if matches!(
                wifi.state.as_str(),
                "connected" | "associating" | "authenticating"
            ) {
                let mut help = view_node("network_wifi_connection_note", ViewNodeKind::Help)?;
                let target = current_label.as_deref().unwrap_or("the current network");
                help.help = Some(if wifi.state == "connected" {
                    format!("Connected to {target}. Select Disconnect before scanning for other networks.")
                } else {
                    format!("Connecting to {target}. Select Disconnect to cancel before scanning for other networks.")
                });
                scan_children.push(help);
            } else {
                let mut help = view_node("network_wifi_no_networks", ViewNodeKind::Help)?;
                help.help = Some("No networks found. Select Scan to search again.".to_owned());
                scan_children.push(help);
            }
        } else {
            let mut rows = vec![json!(["Network", "Signal", "Channel", "Security", "Profile"])];
            for network in &wifi.networks {
                let saved = wifi.saved_networks.iter().any(|candidate| candidate == &network.ssid);
                let profile = if !saved {
                    ""
                } else if wifi.state == "connected"
                    && wifi.current_ssid.as_ref() == Some(&network.ssid)
                {
                    "Connected"
                } else {
                    "Saved"
                };
                rows.push(json!([
                    network.label,
                    format!("{} dBm", network.rssi_dbm),
                    network.channel,
                    network.security,
                    profile,
                ]));
            }
            let mut table = view_node("network_wifi_networks", ViewNodeKind::Table)?;
            table.label = Some("Available networks".to_owned());
            table.value = Some(Value::Array(rows));
            table.help = Some(
                "Select a network to connect. Successful connections are remembered in a root-only profile file; the station supports WPA2-Personal with CCMP."
                    .to_owned(),
            );
            let selected = ephemeral
                .get("wifi_selected")
                .and_then(Value::as_str)
                .unwrap_or_default();
            table.extensions.insert(
                SELECTION_EXTENSION.to_owned(),
                json!({
                    "capability": CAP_WIFI_SELECT,
                    "argument": "network",
                    "key_column": 0,
                    "selected": selected,
                    "ephemeral": true
                }),
            );
            scan_children.push(table);
        }
        nodes.push(section_node(
            "network_wifi_networks_section",
            "Available networks",
            scan_children,
        )?);

        if ephemeral.get("wifi_dialog").and_then(Value::as_str) == Some("connect")
            && let Some(dialog) = self.wifi_dialog_node(draft)?
        {
            nodes.push(dialog);
        }
        let mut builder = ViewBuilder::new("Network");
        for node in nodes {
            builder = builder.push(node)?;
        }
        Ok(builder.build())
    }

    fn wifi_dialog_node(&self, draft: &Value) -> Result<Option<ViewNode>, ProtocolError> {
        let ephemeral = Self::wifi_ephemeral(draft);
        let Some(selected) = ephemeral.get("wifi_selected").and_then(Value::as_str) else {
            return Ok(None);
        };
        let mut children = Vec::new();
        children.push(read_only_node(
            "network_wifi_dialog_network",
            "Network",
            selected,
            None,
        )?);
        if let Some(security) = ephemeral.get("wifi_selected_security").and_then(Value::as_str) {
            children.push(read_only_node(
                "network_wifi_dialog_security",
                "Security",
                security,
                None,
            )?);
        }
        if let Some(rssi) = ephemeral.get("wifi_selected_rssi").and_then(Value::as_i64) {
            children.push(read_only_node(
                "network_wifi_dialog_signal",
                "Signal",
                format!("{rssi} dBm"),
                None,
            )?);
        }
        let mut password = view_node("network_wifi_passphrase", ViewNodeKind::Secret)?;
        password.label = Some("WPA2 password".to_owned());
        password.value = Some(json!(""));
        password.help = Some(
            "8–63 printable ASCII characters. Sent directly to the radio and saved only after a successful connection in a root-only 0600 profile file; stored credentials are not encrypted at rest."
                .to_owned(),
        );
        password.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": CAP_WIFI_CONFIGURE, "argument": "passphrase"}),
        );
        children.push(password);
        let (staged, tone) = if self.staged_passphrase.borrow().is_some() {
            ("staged (enter again to replace)", Some("success"))
        } else {
            ("not entered", Some("muted"))
        };
        children.push(read_only_node(
            "network_wifi_password_state",
            "Password",
            staged,
            tone,
        )?);
        children.push(immediate_inline_action_node(
            "network_wifi_connect",
            "Connect",
            CAP_WIFI_CONNECT,
        )?);
        let mut cancel = action_node("network_wifi_cancel", "Cancel", CAP_WIFI_CANCEL, Some(json!({})))?;
        cancel.extensions.insert(
            DIALOG_CANCEL_EXTENSION.to_owned(),
            json!(true),
        );
        cancel.extensions.insert(INLINE_ACTION_EXTENSION.to_owned(), json!(true));
        children.push(cancel);
        let mut dialog = view_node("network_wifi_dialogs", ViewNodeKind::Dialogs)?;
        dialog.title = Some("Connect to Wi-Fi".to_owned());
        dialog.children = children;
        Ok(Some(dialog))
    }

    fn interfaces_view(&self, config: &NetworkConfig) -> Result<View, ProtocolError> {
        let live = self.live_or_unavailable();
        let mut nodes = Vec::new();
        let live_children = if live.available {
            if live.interfaces.is_empty() {
                vec![help_node("network_live_empty", "No interfaces reported by netd.")?]
            } else {
                let mut rows = vec![json!(["Interface", "State", "IPv4 address", "MAC", "MTU"])];
                for interface in &live.interfaces {
                    rows.push(json!([
                        interface.name,
                        interface.state_text(),
                        interface.address_text(),
                        interface.mac,
                        interface.mtu,
                    ]));
                }
                let mut table = view_node("network_live_interfaces", ViewNodeKind::Table)?;
                table.label = Some("Current interfaces".to_owned());
                table.value = Some(Value::Array(rows));
                vec![table]
            }
        } else {
            vec![help_node(
                "network_live_unavailable",
                &format!(
                    "Live interface state unavailable: {}",
                    live.detail.as_deref().unwrap_or("unknown error")
                ),
            )?]
        };
        nodes.push(section_node(
            "network_live_section",
            "Live interfaces",
            live_children,
        )?);

        let identity = vec![bound_text_field(
            "network_hostname",
            "Hostname",
            &config.hostname.clone().unwrap_or_default(),
            None,
            "hostname",
            "Hostname applied through sysd at boot. Leave empty for the image default.",
        )?];
        nodes.push(section_node(
            "network_identity_section",
            "System identity",
            identity,
        )?);

        for name in Self::interface_names(config, &live) {
            let interface = config.interface(&name);
            let static_network = interface.and_then(|interface| interface.static_network.as_ref());
            let children = vec![
                mode_field(&name, interface.map_or(NetworkMode::Dhcp, |value| value.mode))?,
                bound_text_field(
                    &format!("network_{name}_address"),
                    "IPv4 address",
                    &static_network.map(|network| network.address.to_string()).unwrap_or_default(),
                    Some(&name),
                    "address",
                    "Static IPv4 address used when mode is static.",
                )?,
                bound_numeric_field(
                    &format!("network_{name}_prefix"),
                    "Prefix length",
                    static_network.map_or(24, |network| network.prefix),
                    &name,
                    "prefix",
                    "Prefix length 0–32 used when mode is static.",
                )?,
                bound_text_field(
                    &format!("network_{name}_gateway"),
                    "Default gateway",
                    &static_network
                        .and_then(|network| network.gateway)
                        .map(|gateway| gateway.to_string())
                        .unwrap_or_default(),
                    Some(&name),
                    "gateway",
                    "IPv4 gateway used when mode is static; may be empty.",
                )?,
                bound_text_field(
                    &format!("network_{name}_dns"),
                    "DNS servers",
                    &static_network
                        .map(|network| {
                            network
                                .dns
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default(),
                    Some(&name),
                    "dns",
                    "Comma-separated IPv4 DNS servers used when mode is static.",
                )?,
            ];
            nodes.push(section_node(
                format!("network_interface_{name}_section"),
                format!("Configure {name}"),
                children,
            )?);
        }
        nodes.push(help_node("network_apply_help", BOOT_APPLY_NOTE)?);
        nodes.push(apply_node("network_apply", "Apply network configuration")?);
        let mut builder = ViewBuilder::new("Network");
        for node in nodes {
            builder = builder.push(node)?;
        }
        Ok(builder.build())
    }

    fn dns_view(&self, config: &NetworkConfig, live: &LiveState) -> Result<View, ProtocolError> {
        let mut fields = Vec::new();
        for name in Self::interface_names(config, live) {
            let dns = config
                .interface(&name)
                .and_then(|interface| interface.static_network.as_ref())
                .map(|network| {
                    network
                        .dns
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            fields.push(bound_text_field(
                &format!("network_dns_{name}"),
                &format!("DNS servers · {name}"),
                &dns,
                Some(&name),
                "dns",
                "Comma-separated IPv4 DNS servers used in static mode.",
            )?);
        }
        fields.push(help_node(
            "network_dns_help",
            "DHCP-provided resolvers follow the active lease through resolvd; static DNS entries are saved with the interface configuration and applied at boot.",
        )?);
        fields.push(apply_node("network_dns_apply", "Apply DNS configuration")?);
        let section = section_node("network_dns_section", "DNS", fields)?;
        Ok(ViewBuilder::new("Network").push(section)?.build())
    }

    fn routing_view(&self, config: &NetworkConfig, live: &LiveState) -> Result<View, ProtocolError> {
        let mut nodes = Vec::new();
        let route_children = if live.available {
            if live.routes.is_empty() {
                vec![help_node("network_routes_empty", "No routes reported by netd.")?]
            } else {
                let mut rows = vec![json!(["Destination", "Gateway", "Interface"])];
                for route in &live.routes {
                    rows.push(json!([
                        format!("{}/{}", route.destination, route.prefix),
                        route.gateway.clone().unwrap_or_else(|| "—".to_owned()),
                        route.interface,
                    ]));
                }
                let mut table = view_node("network_live_routes", ViewNodeKind::Table)?;
                table.label = Some("Current routes".to_owned());
                table.value = Some(Value::Array(rows));
                vec![table]
            }
        } else {
            vec![help_node(
                "network_routes_unavailable",
                &format!(
                    "Live routing table unavailable: {}",
                    live.detail.as_deref().unwrap_or("unknown error")
                ),
            )?]
        };
        nodes.push(section_node(
            "network_routes_section",
            "Live routes",
            route_children,
        )?);
        let mut fields = Vec::new();
        for name in Self::interface_names(config, live) {
            let gateway = config
                .interface(&name)
                .and_then(|interface| interface.static_network.as_ref())
                .and_then(|network| network.gateway)
                .map(|gateway| gateway.to_string())
                .unwrap_or_default();
            fields.push(bound_text_field(
                &format!("network_gateway_{name}"),
                &format!("Gateway · {name}"),
                &gateway,
                Some(&name),
                "gateway",
                "IPv4 default gateway used when mode is static; may be empty.",
            )?);
        }
        fields.push(apply_node("network_gateway_apply", "Apply gateway configuration")?);
        nodes.push(section_node(
            "network_gateway_section",
            "Configured gateways",
            fields,
        )?);
        let mut builder = ViewBuilder::new("Network");
        for node in nodes {
            builder = builder.push(node)?;
        }
        Ok(builder.build())
    }

    fn mptcp_view(&self, config: &NetworkConfig) -> Result<View, ProtocolError> {
        let mut enabled = view_node("network_mptcp_enabled", ViewNodeKind::Boolean)?;
        enabled.label = Some("Enable MPTCP".to_owned());
        enabled.value = Some(json!(config.mptcp));
        enabled.help = Some(
            "Negotiate MPTCP for ordinary TCP sockets. Saved changes take effect when netd starts."
                .to_owned(),
        );
        enabled.extensions.insert(
            BINDING_EXTENSION.to_owned(),
            json!({"capability": CAP_CONFIGURE, "argument": "mptcp"}),
        );
        let section = section_node(
            "network_mptcp_section",
            "MPTCP",
            vec![enabled, apply_node("network_mptcp_apply", "Apply MPTCP configuration")?],
        )?;
        Ok(ViewBuilder::new("Network").push(section)?.build())
    }

    fn configure_draft(&self, draft: &mut Value, arguments: &Value) -> Result<(), ProtocolError> {
        let args = arguments.as_object().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Validation, "arguments must be an object")
        })?;
        for key in args.keys() {
            if !matches!(
                key.as_str(),
                "hostname" | "mptcp" | "interface" | "mode" | "address" | "prefix" | "gateway" | "dns" | "country"
            ) {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    format!("unknown network configuration argument `{key}`"),
                ));
            }
        }
        let country = match args.get("country") {
            Some(Value::String(text)) => Some(normalize_wifi_country(text)?),
            Some(_) => {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    "Wi-Fi country must be a string",
                ));
            }
            None => None,
        };
        let current = json_to_config(draft).or_else(|_| self.backend.read_config())?;
        let mut canonical = config_to_json(&current);
        let root = canonical
            .as_object_mut()
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "invalid network draft"))?;
        if let Some(value) = args.get("hostname") {
            let text = value.as_str().ok_or_else(|| {
                ProtocolError::new(ErrorCode::Validation, "hostname must be a string")
            })?;
            if text.is_empty() {
                root.insert("hostname".to_owned(), Value::Null);
            } else {
                validate_hostname(text)
                    .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
                root.insert("hostname".to_owned(), json!(text));
            }
        }
        if let Some(value) = args.get("mptcp") {
            let enabled = value.as_bool().ok_or_else(|| {
                ProtocolError::new(ErrorCode::Validation, "mptcp must be boolean")
            })?;
            root.insert("mptcp".to_owned(), json!(enabled));
        }
        let interface_fields = ["mode", "address", "prefix", "gateway", "dns"]
            .iter()
            .any(|key| args.contains_key(*key));
        if args.contains_key("interface") && !interface_fields {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "interface requires at least one interface field",
            ));
        }
        if interface_fields {
            let interface = match args.get("interface") {
                Some(Value::String(name)) => name.clone(),
                Some(_) => {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "interface must be a string",
                    ));
                }
                None => DEFAULT_WIRED_INTERFACE.to_owned(),
            };
            validate_interface_name(&interface)
                .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
            if interface == "lo" {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    "loopback is not configurable",
                ));
            }
            let interfaces = root
                .entry("interfaces")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "interfaces must be an object")
                })?;
            let entry = interfaces
                .entry(interface)
                .or_insert_with(|| interface_to_json(None));
            let interface_object = entry.as_object_mut().ok_or_else(|| {
                ProtocolError::new(ErrorCode::Validation, "interface must be an object")
            })?;
            if let Some(value) = args.get("mode") {
                let mode = value.as_str().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "mode must be a string")
                })?;
                parse_mode(mode)?;
                interface_object.insert("mode".to_owned(), json!(mode));
            }
            if let Some(value) = args.get("address") {
                let text = value.as_str().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "address must be a string")
                })?;
                if text.trim().is_empty() {
                    interface_object.insert("address".to_owned(), Value::Null);
                } else {
                    interface_object.insert(
                        "address".to_owned(),
                        json!(parse_ipv4_field(value, "static")?.map(|address| address.to_string())),
                    );
                }
            }
            if let Some(value) = args.get("prefix") {
                let number = value.as_u64().ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::Validation,
                        "prefix must be an integer between 0 and 32",
                    )
                })?;
                if number > 32 {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "prefix must be an integer between 0 and 32",
                    ));
                }
                interface_object.insert("prefix".to_owned(), json!(number));
            }
            if let Some(value) = args.get("gateway") {
                let text = value.as_str().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "gateway must be a string")
                })?;
                if text.trim().is_empty() {
                    interface_object.insert("gateway".to_owned(), Value::Null);
                } else {
                    interface_object.insert(
                        "gateway".to_owned(),
                        json!(parse_ipv4_field(value, "gateway")?.map(|gateway| gateway.to_string())),
                    );
                }
            }
            if let Some(value) = args.get("dns") {
                let servers = parse_dns_field(value)?;
                interface_object.insert(
                    "dns".to_owned(),
                    json!(servers.iter().map(ToString::to_string).collect::<Vec<_>>()),
                );
            }
        }
        let config = json_to_config(&canonical)?;
        let mut normalized = config_to_json(&config);
        reattach_ephemeral(draft, &mut normalized);
        if let Some(country) = country {
            normalized
                .as_object_mut()
                .expect("network draft object")
                .insert(
                    "wifi_country_input".to_owned(),
                    json!(country.unwrap_or_default()),
                );
        }
        *draft = normalized;
        Ok(())
    }

    fn wifi_select(&self, draft: &mut Value, arguments: &Value) -> Result<(), ProtocolError> {
        let network = arguments
            .get("network")
            .and_then(Value::as_str)
            .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "network name is required"))?;
        let status = self.backend.wifi_status()?;
        let network = status
            .networks
            .iter()
            .find(|candidate| candidate.label == network)
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Validation,
                    "The network is not in the latest scan results; scan again.",
                )
            })?;
        if !network.supported {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "This network is not supported (requires WPA2-Personal with CCMP).",
            ));
        }
        self.clear_passphrase();
        let object = draft_object_mut(draft);
        object.insert("wifi_selected".to_owned(), json!(network.label));
        object.insert(
            "wifi_selected_ssid".to_owned(),
            json!(wifi::hex_encode(&network.ssid)),
        );
        object.insert(
            "wifi_selected_frequency".to_owned(),
            json!(network.frequency_mhz),
        );
        object.insert("wifi_selected_rssi".to_owned(), json!(network.rssi_dbm));
        object.insert(
            "wifi_selected_security".to_owned(),
            json!(network.security),
        );
        object.insert("wifi_dialog".to_owned(), json!("connect"));
        Ok(())
    }

    fn wifi_connect(&self, draft: &mut Value) -> Result<(), ProtocolError> {
        let ephemeral = draft.as_object().cloned().unwrap_or_default();
        if ephemeral.get("wifi_dialog").and_then(Value::as_str) != Some("connect") {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                "No Wi-Fi connection dialog is open.",
            ));
        }
        let ssid = ephemeral
            .get("wifi_selected_ssid")
            .and_then(Value::as_str)
            .and_then(wifi::hex_decode)
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Validation,
                    "Select a network from the scan results first.",
                )
            })?;
        let frequency = ephemeral
            .get("wifi_selected_frequency")
            .and_then(Value::as_u64)
            .and_then(|value| u16::try_from(value).ok())
            .filter(|value| *value > 0);
        let passphrase = self
            .staged_passphrase
            .borrow_mut()
            .take()
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::Validation,
                    "Enter the WPA2 password, then select Connect.",
                )
            })?;
        let label = ephemeral
            .get("wifi_selected")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.backend
            .wifi_connect(&ssid, passphrase.as_str(), frequency)?;
        drop(passphrase);
        let object = draft_object_mut(draft);
        object.remove("wifi_dialog");
        object.remove("wifi_selected");
        object.remove("wifi_selected_ssid");
        object.remove("wifi_selected_frequency");
        object.remove("wifi_selected_rssi");
        object.remove("wifi_selected_security");
        if !label.is_empty() {
            object.insert("wifi_active_ssid".to_owned(), json!(label));
        }
        Ok(())
    }

    fn wifi_cancel(&self, draft: &mut Value) {
        self.clear_passphrase();
        let object = draft_object_mut(draft);
        for key in [
            "wifi_dialog",
            "wifi_selected",
            "wifi_selected_ssid",
            "wifi_selected_frequency",
            "wifi_selected_rssi",
            "wifi_selected_security",
        ] {
            object.remove(key);
        }
    }

    fn wifi_forget(&self, draft: &mut Value, arguments: &Value) -> Result<(), ProtocolError> {
        let args = arguments.as_object().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Validation, "arguments must be an object")
        })?;
        for key in args.keys() {
            if key != "network" {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    format!("unknown Wi-Fi forget argument `{key}`"),
                ));
            }
        }
        let target = match args.get("network") {
            None => None,
            Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
            Some(_) => {
                return Err(ProtocolError::new(
                    ErrorCode::Validation,
                    "network must be a non-empty saved SSID label",
                ));
            }
        };
        let status = if target.is_some() {
            Some(self.backend.wifi_status()?)
        } else {
            None
        };
        let ssid = match &target {
            Some(label) => Some(
                status
                    .as_ref()
                    .expect("status loaded for saved profile lookup")
                    .saved_networks
                    .iter()
                    .find(|candidate| wifi::display_ssid(candidate) == *label)
                    .cloned()
                    .ok_or_else(|| {
                        ProtocolError::new(
                            ErrorCode::Validation,
                            "The saved network is no longer present; refresh the page.",
                        )
                    })?,
            ),
            None => None,
        };
        let current = status
            .as_ref()
            .and_then(|status| status.current_ssid.as_deref());
        let forgetting_current = ssid.is_none()
            || current.is_some_and(|current| Some(current) == ssid.as_deref());
        self.backend.wifi_forget(ssid.as_deref())?;
        self.clear_passphrase();
        let object = draft_object_mut(draft);
        if forgetting_current {
            object.remove("wifi_active_ssid");
        }
        if let Some(ssid) = &ssid {
            let selected = object
                .get("wifi_selected_ssid")
                .and_then(Value::as_str)
                .and_then(wifi::hex_decode);
            if selected.as_deref() == Some(ssid.as_slice()) {
                for key in [
                    "wifi_dialog",
                    "wifi_selected",
                    "wifi_selected_ssid",
                    "wifi_selected_frequency",
                    "wifi_selected_rssi",
                    "wifi_selected_security",
                ] {
                    object.remove(key);
                }
            }
        } else {
            for key in [
                "wifi_dialog",
                "wifi_selected",
                "wifi_selected_ssid",
                "wifi_selected_frequency",
                "wifi_selected_rssi",
                "wifi_selected_security",
                "wifi_active_ssid",
            ] {
                object.remove(key);
            }
        }
        Ok(())
    }
}

fn draft_object_mut(draft: &mut Value) -> &mut Map<String, Value> {
    if !draft.is_object() {
        *draft = json!({});
    }
    draft.as_object_mut().expect("draft object")
}

fn wifi_state_text(state: &str) -> (String, Option<&'static str>) {
    match state {
        "idle" => ("Idle".to_owned(), None),
        "scanning" => ("Scanning".to_owned(), Some("warning")),
        "associating" | "authenticating" => ("Connecting".to_owned(), Some("warning")),
        "connected" => ("Connected".to_owned(), Some("success")),
        "failed" => ("Connection failed".to_owned(), Some("error")),
        "controller_fault" => ("Controller fault".to_owned(), Some("error")),
        "rf_disabled" => ("Radio disabled".to_owned(), Some("warning")),
        "unavailable" => ("Unavailable".to_owned(), Some("muted")),
        other => (other.to_owned(), None),
    }
}

fn wifi_status_to_json(status: &WifiStatus) -> Value {
    json!({
        "available": status.available,
        "detail": status.detail,
        "state": status.state,
        "channel": status.channel,
        "frequency_mhz": status.frequency_mhz,
        "current_ssid": status.current_ssid.as_deref().map(wifi::display_ssid),
        "saved_networks": status.saved_networks.iter().map(|ssid| {
            let label = wifi::display_ssid(ssid);
            json!({"ssid": label, "label": label})
        }).collect::<Vec<_>>(),
        "networks": status.networks.iter().map(|network| json!({
            "ssid": wifi::display_ssid(&network.ssid),
            "label": network.label,
            "rssi_dbm": network.rssi_dbm,
            "channel": network.channel,
            "frequency_mhz": network.frequency_mhz,
            "security": network.security,
            "supported": network.supported,
        })).collect::<Vec<_>>(),
    })
}

fn live_state_to_json(live: &LiveState) -> Value {
    json!({
        "available": live.available,
        "detail": live.detail,
        "interfaces": live.interfaces.iter().map(|interface| json!({
            "name": interface.name,
            "up": interface.up,
            "link_up": interface.link_up,
            "loopback": interface.loopback,
            "address": interface.address,
            "prefix": interface.prefix,
            "mtu": interface.mtu,
            "mac": interface.mac,
        })).collect::<Vec<_>>(),
        "routes": live.routes.iter().map(|route| json!({
            "destination": route.destination,
            "prefix": route.prefix,
            "gateway": route.gateway,
            "interface": route.interface,
        })).collect::<Vec<_>>(),
    })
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
        node.extensions
            .insert(TONE_EXTENSION.to_owned(), json!(tone));
    }
    Ok(node)
}

fn help_node(id: &str, text: &str) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::Help)?;
    node.help = Some(text.to_owned());
    Ok(node)
}

fn bound_text_field(
    id: &str,
    label: &str,
    value: &str,
    interface: Option<&str>,
    argument: &str,
    help: &str,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::Text)?;
    node.label = Some(label.to_owned());
    node.value = Some(json!(value));
    node.help = Some(help.to_owned());
    let binding = match interface {
        Some(interface) => json!({
            "capability": CAP_CONFIGURE,
            "argument": argument,
            "base": {"interface": interface}
        }),
        None => json!({"capability": CAP_CONFIGURE, "argument": argument}),
    };
    node.extensions
        .insert(BINDING_EXTENSION.to_owned(), binding);
    Ok(node)
}

fn bound_numeric_field(
    id: &str,
    label: &str,
    value: u8,
    interface: &str,
    argument: &str,
    help: &str,
) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(id, ViewNodeKind::Numeric)?;
    node.label = Some(label.to_owned());
    node.value = Some(json!(value));
    node.help = Some(help.to_owned());
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({
            "capability": CAP_CONFIGURE,
            "argument": argument,
            "base": {"interface": interface}
        }),
    );
    Ok(node)
}

fn mode_field(interface: &str, mode: NetworkMode) -> Result<ViewNode, ProtocolError> {
    let mut node = view_node(format!("network_{interface}_mode"), ViewNodeKind::Choice)?;
    node.label = Some("Mode".to_owned());
    node.value = Some(json!(mode_name(mode)));
    node.help = Some(
        "DHCP or static IPv4 addressing. Saved changes apply at the next boot.".to_owned(),
    );
    node.extensions.insert(
        OPTIONS_EXTENSION.to_owned(),
        json!(["dhcp", "static"]),
    );
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({
            "capability": CAP_CONFIGURE,
            "argument": "mode",
            "base": {"interface": interface}
        }),
    );
    Ok(node)
}

fn immediate_action_node(
    id: &str,
    label: &str,
    capability: &str,
) -> Result<ViewNode, ProtocolError> {
    let mut node = action_node(id, label, capability, Some(json!({})))?;
    node.extensions
        .insert(IMMEDIATE_ACTION_EXTENSION.to_owned(), json!(true));
    node.extensions
        .insert(INLINE_ACTION_EXTENSION.to_owned(), json!(true));
    Ok(node)
}

fn immediate_inline_action_node(
    id: &str,
    label: &str,
    capability: &str,
) -> Result<ViewNode, ProtocolError> {
    immediate_action_node(id, label, capability)
}

impl SetupModule for NetworkModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let config = self.backend.read_config()?;
        let persistent = config_to_json(&config);
        let live = self.live_or_unavailable();
        let wifi = self.wifi_or_unavailable();
        let running = live_state_to_json(&live);
        let observed = json!({
            "live": running.clone(),
            "wifi": wifi_status_to_json(&wifi),
        });
        Ok(ProbeResult {
            class: "network".to_owned(),
            revision: revision_for(&persistent),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed,
            running,
            persistent,
            differences: Vec::new(),
            updated_at: timestamp(),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        let config = json_to_config(draft).unwrap_or(self.backend.read_config()?);
        let live = self.live_or_unavailable();
        match page {
            PAGE_INTERFACES => self.interfaces_view(&config),
            PAGE_WIFI => self.wifi_view(draft, &live),
            PAGE_DNS => self.dns_view(&config, &live),
            PAGE_ROUTING => self.routing_view(&config, &live),
            PAGE_MPTCP => self.mptcp_view(&config),
            other => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown network page `{other}`"),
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
            CAP_CONFIG => Ok(InvokeResult::query(self.current_json()?)),
            CAP_WIFI_STATUS => {
                let status = self.wifi_or_unavailable();
                Ok(InvokeResult::query(wifi_status_to_json(&status)))
            }
            CAP_CONFIGURE => {
                self.configure_draft(draft, arguments)?;
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_SCAN => {
                self.backend.wifi_scan()?;
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_SELECT => {
                self.wifi_select(draft, arguments)?;
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_CONFIGURE => {
                let args = arguments.as_object().ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "arguments must be an object")
                })?;
                for key in args.keys() {
                    if key != "passphrase" {
                        return Err(ProtocolError::new(
                            ErrorCode::Validation,
                            format!("unknown Wi-Fi configuration argument `{key}`"),
                        ));
                    }
                }
                let passphrase = args.get("passphrase").and_then(Value::as_str).ok_or_else(|| {
                    ProtocolError::new(ErrorCode::Validation, "passphrase is required")
                })?;
                wifi::validate_passphrase(passphrase)
                    .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
                *self.staged_passphrase.borrow_mut() = Some(Zeroizing::new(passphrase.to_owned()));
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_CONNECT => {
                if !arguments.as_object().is_some_and(Map::is_empty) {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "Wi-Fi connect takes no arguments",
                    ));
                }
                self.wifi_connect(draft)?;
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_CANCEL => {
                self.wifi_cancel(draft);
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_DISCONNECT => {
                self.backend.wifi_disconnect()?;
                self.clear_passphrase();
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_RECONNECT => {
                self.backend.wifi_reconnect()?;
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_FORGET => {
                self.wifi_forget(draft, arguments)?;
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_COUNTRY_SAVE => {
                if !arguments.as_object().is_some_and(Map::is_empty) {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "Wi-Fi country save takes no arguments",
                    ));
                }
                let _ = self.draft_country_target(draft)?;
                Ok(InvokeResult::mutation("draft"))
            }
            CAP_WIFI_REFRESH => Ok(InvokeResult::mutation("draft")),
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown network capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let country_change = match self.draft_country_target(draft) {
            Ok(Some(target)) => self.backend.wifi_country().as_deref() != target.as_deref(),
            Ok(None) => false,
            Err(error) => {
                return Ok(ValidationResult {
                    valid: false,
                    errors: vec![ValidationIssue {
                        path: None,
                        code: Some("invalid_wifi_country".to_owned()),
                        message: error.message,
                    }],
                    warnings: Vec::new(),
                    draft_revision: "draft".to_owned(),
                });
            }
        };
        match json_to_config(draft) {
            Ok(config) => {
                let after = config_to_json(&config);
                let before = self
                    .backend
                    .read_config()
                    .ok()
                    .map(|persistent| config_to_json(&persistent));
                let warnings = if before.as_ref() == Some(&after) && !country_change {
                    Vec::new()
                } else {
                    vec![ValidationIssue {
                        path: None,
                        code: Some("boot_apply".to_owned()),
                        message: BOOT_APPLY_NOTE.to_owned(),
                    }]
                };
                Ok(ValidationResult {
                    valid: true,
                    errors: Vec::new(),
                    warnings,
                    draft_revision: "draft".to_owned(),
                })
            }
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
        let before = config_to_json(&json_to_config(&base.persistent)?);
        let config = json_to_config(draft)?;
        let after = config_to_json(&config);
        let config_changed = before != after;
        let country_change = match self.draft_country_target(draft)? {
            Some(target) => {
                let current = self.backend.wifi_country();
                if current.as_deref() != target.as_deref() {
                    Some((current, target))
                } else {
                    None
                }
            }
            None => None,
        };
        if !config_changed && country_change.is_none() {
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
        if config_changed {
            let before_fields = flatten_config(&before);
            let after_fields = flatten_config(&after);
            let keys: BTreeSet<String> = before_fields
                .keys()
                .chain(after_fields.keys())
                .cloned()
                .collect();
            for key in keys {
                let old = before_fields.get(&key).cloned();
                let new = after_fields.get(&key).cloned();
                if old != new {
                    diff.push(PlanDiffEntry {
                        target: format!("network.{key}"),
                        action: "set".to_owned(),
                        field: Some(key),
                        before: old,
                        after: new,
                        sensitive: false,
                    });
                }
            }
            steps.push(PlanStep {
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
            });
            targets.push("network.config".to_owned());
        }
        if let Some((old, new)) = country_change {
            diff.push(PlanDiffEntry {
                target: "network.wifi_country".to_owned(),
                action: if new.is_some() { "set" } else { "clear" }.to_owned(),
                field: Some("wifi_country".to_owned()),
                before: old.clone().map(Value::String),
                after: new.clone().map(Value::String),
                sensitive: false,
            });
            steps.push(PlanStep {
                step_id: "network.wifi_country".to_owned(),
                owner: "raven-module-network".to_owned(),
                target: "network.wifi_country_file".to_owned(),
                action: "write".to_owned(),
                field: None,
                before: Some(json!(old)),
                after: Some(json!(new)),
                sensitive: false,
                semantics: TransactionSemantics::Compensating,
                resources: vec!["file:/etc/raven/wifi-country".to_owned()],
                depends_on: if config_changed {
                    vec!["network.config".to_owned()]
                } else {
                    Vec::new()
                },
            });
            targets.push("network.wifi_country".to_owned());
        }
        Ok(ModulePlan {
            diff,
            steps,
            targets,
            warnings: vec![BOOT_APPLY_NOTE.to_owned()],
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
        let country_target = self.draft_country_target(draft)?;
        self.backend.write_config(&config)?;
        let after = config_to_json(&self.backend.read_config()?);
        if after != config_to_json(&config) {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                "network configuration verification failed after apply",
            ));
        }
        if let Some(target) = country_target {
            self.backend.wifi_set_country(target.as_deref())?;
            if self.backend.wifi_country().as_deref() != target.as_deref() {
                return Err(ProtocolError::new(
                    ErrorCode::Apply,
                    "Wi-Fi country verification failed after apply",
                ));
            }
        }
        self.clear_passphrase();
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.backend.restore(prepared)
    }
}

fn flatten_config(config: &Value) -> BTreeMap<String, Value> {
    let mut fields = BTreeMap::new();
    let Some(object) = config.as_object() else {
        return fields;
    };
    for key in ["hostname", "mptcp"] {
        if let Some(value) = object.get(key) {
            fields.insert(key.to_owned(), value.clone());
        }
    }
    if let Some(interfaces) = object.get("interfaces").and_then(Value::as_object) {
        for (name, interface) in interfaces {
            if let Some(interface) = interface.as_object() {
                for field in ["mode", "address", "prefix", "gateway", "dns"] {
                    fields.insert(
                        format!("interfaces.{name}.{field}"),
                        interface.get(field).cloned().unwrap_or(Value::Null),
                    );
                }
            }
        }
    }
    fields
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
