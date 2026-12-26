// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Strict reader for `/etc/raven/conf.d/network.toml` in the target process.
//!
//! The host-side `raven-config` crate is the authoring and validation path; this module is the
//! `no_std` boot-time re-validation so a hand-edited or corrupt drop-in never reaches the stack.
//! It parses `[network]`, per-interface `[network.interface.<name>]` tables, their `.static`
//! tables and the legacy top-level `mode`/`[network.static]` pair, and rejects unknown keys,
//! duplicate keys and out-of-range values with a line number.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Longest accepted hostname, matching `hostname` and `sysd`.
pub const HOSTNAME_MAX: usize = 64;

/// The drop-in path, relative to the configuration root.
pub const NETWORK_DROP_IN: &str = "/etc/raven/conf.d/network.toml";

/// Interface name used by the legacy top-level `mode`/`[network.static]` keys.
pub const DEFAULT_WIRED_INTERFACE: &str = "eth0";

/// How the interface gets its IPv4 address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkMode {
    /// Keep the image's DHCP-first behaviour.
    Dhcp,
    /// Use the explicit static parameters.
    Static,
}

/// Validated static parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticConfig {
    /// Interface address.
    pub addr: [u8; 4],
    /// Prefix length.
    pub prefix: u8,
    /// Default gateway, never zero.
    pub gateway: Option<[u8; 4]>,
    /// DNS servers kept available to resolvd.
    pub dns: Vec<[u8; 4]>,
}

/// Addressing configuration for one named interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceConfig {
    /// Addressing mode.
    pub mode: NetworkMode,
    /// Static parameters when the mode is static.
    pub static_config: Option<StaticConfig>,
}

/// A validated network drop-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkConfig {
    /// Negotiate MPTCP on ordinary TCP sockets.
    pub mptcp: bool,
    /// Configured hostname.
    pub hostname: Option<String>,
    /// Per-interface addressing by interface name.
    pub interfaces: BTreeMap<String, InterfaceConfig>,
}

impl NetworkConfig {
    /// Addressing for one interface, when explicitly configured.
    #[must_use]
    pub fn interface(&self, name: &str) -> Option<&InterfaceConfig> {
        self.interfaces.get(name)
    }

    /// Effective mode for one interface; an unconfigured interface keeps DHCP-first.
    #[must_use]
    pub fn mode_for(&self, name: &str) -> NetworkMode {
        self.interfaces
            .get(name)
            .map_or(NetworkMode::Dhcp, |interface| interface.mode)
    }

    /// Static parameters to hand to one interface, if configured for static addressing.
    #[must_use]
    pub fn static_config_for(&self, name: &str) -> Option<StaticConfig> {
        self.interfaces
            .get(name)
            .and_then(|interface| interface.static_config.clone())
    }

    /// Static parameters for the legacy wired interface.
    #[must_use]
    pub fn static_config(&self) -> Option<StaticConfig> {
        self.static_config_for(DEFAULT_WIRED_INTERFACE)
    }
}

/// Why the boot-time load did not produce a configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The file service or initfs is not registered yet; retry the boot.
    NotReady,
    /// The file was readable but invalid.
    Invalid(String),
}

impl LoadError {
    /// Human-readable detail.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::NotReady => String::from("file service is not ready"),
            Self::Invalid(message) => message.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Section {
    None,
    Network,
    LegacyStatic,
    Interface(String),
    InterfaceStatic(String),
}

#[derive(Default)]
struct InterfaceBuilder {
    mode: Option<NetworkMode>,
    seen_static: bool,
    address: Option<[u8; 4]>,
    prefix: Option<u8>,
    gateway: Option<[u8; 4]>,
    dns: Option<Vec<[u8; 4]>>,
}

impl InterfaceBuilder {
    fn finish(self, name: &str) -> Result<InterfaceConfig, String> {
        let mode = self
            .mode
            .ok_or_else(|| format!("`network.interface.{name}.mode` is required"))?;
        let has_static = self.seen_static
            || self.address.is_some()
            || self.prefix.is_some()
            || self.gateway.is_some()
            || self.dns.is_some();
        let static_config = if has_static {
            let address = self.address.ok_or_else(|| {
                format!(
                    "`network.interface.{name}.mode` is `static` but `network.interface.{name}.static.address` is missing"
                )
            })?;
            let prefix = self.prefix.ok_or_else(|| {
                format!(
                    "`network.interface.{name}.mode` is `static` but `network.interface.{name}.static.prefix` is missing"
                )
            })?;
            if address == [0; 4] {
                return Err(format!(
                    "`network.interface.{name}.static.address` must not be 0.0.0.0"
                ));
            }
            Some(StaticConfig {
                addr: address,
                prefix,
                gateway: self.gateway,
                dns: self.dns.unwrap_or_default(),
            })
        } else {
            None
        };
        match mode {
            NetworkMode::Static => {
                if static_config.is_none() {
                    return Err(format!(
                        "`network.interface.{name}.mode` is `static` but `network.interface.{name}.static.address` is missing"
                    ));
                }
            }
            // Static values in DHCP mode are validated but ignored, so the same file can switch
            // modes without a rewrite.
            NetworkMode::Dhcp => {
                return Ok(InterfaceConfig {
                    mode,
                    static_config: None,
                });
            }
        }
        Ok(InterfaceConfig {
            mode,
            static_config,
        })
    }
}

/// Parse one drop-in text.
pub fn parse(text: &str) -> Result<NetworkConfig, String> {
    let mut section = Section::None;
    let mut seen_sections = BTreeSet::new();
    let mut hostname = None;
    let mut mptcp = None;
    let mut legacy_mode = None;
    let mut legacy_builder = InterfaceBuilder::default();
    let mut interfaces: BTreeMap<String, InterfaceBuilder> = BTreeMap::new();

    for (index, raw_line) in text.lines().enumerate() {
        let line_no = index + 1;
        let text = strip_comment(raw_line).trim();
        if text.is_empty() {
            continue;
        }
        if let Some(header) = text.strip_prefix('[') {
            let header = header
                .strip_suffix(']')
                .ok_or_else(|| format!("line {line_no}: unterminated section header"))?;
            let header = header.trim();
            let next = if header == "network" {
                Section::Network
            } else if header == "network.static" {
                legacy_builder.seen_static = true;
                Section::LegacyStatic
            } else if let Some(rest) = header.strip_prefix("network.interface.") {
                if let Some(name) = rest.strip_suffix(".static") {
                    validate_interface_name(name)
                        .map_err(|message| format!("line {line_no}: {message}"))?;
                    interfaces.entry(name.to_string()).or_default().seen_static = true;
                    Section::InterfaceStatic(name.to_string())
                } else {
                    validate_interface_name(rest)
                        .map_err(|message| format!("line {line_no}: {message}"))?;
                    interfaces.entry(rest.to_string()).or_default();
                    Section::Interface(rest.to_string())
                }
            } else {
                return Err(format!("line {line_no}: unknown section `[{header}]`"));
            };
            if !seen_sections.insert(header.to_string()) {
                return Err(format!("line {line_no}: duplicate section `[{header}]`"));
            }
            section = next;
            continue;
        }
        let (key, value) = text
            .split_once('=')
            .ok_or_else(|| format!("line {line_no}: missing `=`"))?;
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() || value.is_empty() {
            return Err(format!("line {line_no}: missing key or value"));
        }
        match &section {
            Section::Network => match key {
                "mptcp" => {
                    if mptcp.is_some() {
                        return Err(format!("line {line_no}: duplicate key `network.mptcp`"));
                    }
                    mptcp = Some(value.parse::<bool>().map_err(|_| {
                        format!("line {line_no}: `network.mptcp` must be boolean")
                    })?);
                }
                "hostname" => {
                    if hostname.is_some() {
                        return Err(format!("line {line_no}: duplicate key `network.hostname`"));
                    }
                    let name = parse_string(value, line_no)?;
                    validate_hostname(&name)
                        .map_err(|message| format!("line {line_no}: {message}"))?;
                    hostname = Some(name);
                }
                "mode" => {
                    if legacy_mode.is_some() {
                        return Err(format!("line {line_no}: duplicate key `network.mode`"));
                    }
                    legacy_mode = Some(parse_mode(value, "network.mode", line_no)?);
                }
                other => {
                    return Err(format!("line {line_no}: unknown key `network.{other}`"));
                }
            },
            Section::LegacyStatic => {
                parse_static_key(key, value, line_no, "network.static", &mut legacy_builder)?;
            }
            Section::Interface(name) => {
                let quoted = format!("network.interface.{name}");
                match key {
                    "mode" => {
                        if interfaces
                            .get(name)
                            .is_some_and(|builder| builder.mode.is_some())
                        {
                            return Err(format!("line {line_no}: duplicate key `{quoted}.mode`"));
                        }
                        let mode = parse_mode(value, &quoted, line_no)?;
                        interfaces.entry(name.clone()).or_default().mode = Some(mode);
                    }
                    other => {
                        return Err(format!(
                            "line {line_no}: unknown key `{quoted}.{other}`"
                        ));
                    }
                }
            }
            Section::InterfaceStatic(name) => {
                let quoted = format!("network.interface.{name}.static");
                let builder = interfaces.entry(name.clone()).or_default();
                builder.seen_static = true;
                parse_static_key(key, value, line_no, &quoted, builder)?;
            }
            Section::None => {
                return Err(format!("line {line_no}: key `{key}` is outside a section"));
            }
        }
    }

    if legacy_mode.is_some() || legacy_builder_has_fields(&legacy_builder) {
        let mode = legacy_mode.ok_or_else(|| {
            String::from("`network.mode` is required when `network.static` is present")
        })?;
        if interfaces.contains_key(DEFAULT_WIRED_INTERFACE) {
            return Err(format!(
                "legacy `network.mode`/`network.static` conflicts with `[network.interface.{DEFAULT_WIRED_INTERFACE}]`"
            ));
        }
        legacy_builder.mode = Some(mode);
        interfaces.insert(DEFAULT_WIRED_INTERFACE.to_string(), legacy_builder);
    }

    let mut finished = BTreeMap::new();
    for (name, builder) in interfaces {
        finished.insert(name.clone(), builder.finish(&name)?);
    }
    Ok(NetworkConfig {
        mptcp: mptcp.unwrap_or(true),
        hostname,
        interfaces: finished,
    })
}

fn legacy_builder_has_fields(builder: &InterfaceBuilder) -> bool {
    builder.seen_static
        || builder.address.is_some()
        || builder.prefix.is_some()
        || builder.gateway.is_some()
        || builder.dns.is_some()
}

fn parse_mode(value: &str, prefix: &str, line_no: usize) -> Result<NetworkMode, String> {
    match parse_string(value, line_no)?.as_str() {
        "dhcp" => Ok(NetworkMode::Dhcp),
        "static" => Ok(NetworkMode::Static),
        _ => Err(format!(
            "line {line_no}: `{prefix}.mode` must be `dhcp` or `static`"
        )),
    }
}

fn parse_static_key(
    key: &str,
    value: &str,
    line_no: usize,
    prefix: &str,
    builder: &mut InterfaceBuilder,
) -> Result<(), String> {
    match key {
        "address" => {
            if builder.address.is_some() {
                return Err(format!("line {line_no}: duplicate key `{prefix}.address`"));
            }
            builder.address = Some(parse_ipv4(&parse_string(value, line_no)?, line_no)?);
        }
        "prefix" => {
            if builder.prefix.is_some() {
                return Err(format!("line {line_no}: duplicate key `{prefix}.prefix`"));
            }
            builder.prefix = Some(parse_prefix(value, line_no)?);
        }
        "gateway" => {
            if builder.gateway.is_some() {
                return Err(format!("line {line_no}: duplicate key `{prefix}.gateway`"));
            }
            let parsed = parse_ipv4(&parse_string(value, line_no)?, line_no)?;
            if parsed == [0; 4] {
                return Err(format!(
                    "line {line_no}: `{prefix}.gateway` must not be 0.0.0.0"
                ));
            }
            builder.gateway = Some(parsed);
        }
        "dns" => {
            if builder.dns.is_some() {
                return Err(format!("line {line_no}: duplicate key `{prefix}.dns`"));
            }
            builder.dns = Some(parse_dns(value, line_no, prefix)?);
        }
        other => {
            return Err(format!(
                "line {line_no}: unknown key `{prefix}.{other}`"
            ));
        }
    }
    Ok(())
}

/// Validate one interface-table name (same allowed bytes as `IfName`, at most 16 bytes).
pub fn validate_interface_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 16 {
        return Err(String::from(
            "`network.interface` names must be 1 to 16 bytes",
        ));
    }
    if name
        .bytes()
        .any(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')))
    {
        return Err(format!(
            "`network.interface` name `{name}` contains an invalid byte"
        ));
    }
    Ok(())
}

/// Read the drop-in from the live file service or the initfs fallback.
#[cfg(target_os = "none")]
pub fn load() -> Result<Option<NetworkConfig>, LoadError> {
    let paths = [
        alloc::format!("file:{NETWORK_DROP_IN}"),
        alloc::format!("initfs:{NETWORK_DROP_IN}"),
    ];
    let mut io_error = None;
    for path in &paths {
        match raven_rt::fs::read_to_vec(path) {
            Ok(data) => {
                let text = core::str::from_utf8(&data)
                    .map_err(|_| LoadError::Invalid(alloc::format!("{path}: file is not UTF-8")))?;
                return parse(text).map(Some).map_err(LoadError::Invalid);
            }
            Err(raven_abi::errno::Errno::ENOENT) => continue,
            Err(error) => {
                io_error = Some(alloc::format!("{path}: {}", error.description()));
            }
        }
    }
    if let Some(message) = io_error {
        return Err(LoadError::Invalid(message));
    }
    // Both paths returned ENOENT. If either namespace is mounted, the file is genuinely
    // absent; otherwise the file service is still starting and the caller should retry.
    if raven_rt::fs::stat("/").is_ok() || raven_rt::fs::stat("initfs:/").is_ok() {
        Ok(None)
    } else {
        Err(LoadError::NotReady)
    }
}

/// Validate a hostname with the same rules as `raven-config`.
pub fn validate_hostname(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err(String::from("`network.hostname` must not be empty"));
    }
    if name.len() > HOSTNAME_MAX {
        return Err(alloc::format!(
            "`network.hostname` is longer than {HOSTNAME_MAX} bytes"
        ));
    }
    if name
        .bytes()
        .any(|byte| byte.is_ascii_control() || matches!(byte, b'/' | b'"' | b'\\'))
    {
        return Err(String::from(
            "`network.hostname` contains a control, slash, quote or backslash",
        ));
    }
    if name.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(String::from(
            "`network.hostname` must not contain whitespace",
        ));
    }
    Ok(())
}

fn strip_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            '#' if !in_string => return &line[..index],
            _ => {}
        }
    }
    line
}

fn parse_string(value: &str, line_no: usize) -> Result<String, String> {
    let value = value.trim();
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return Err(format!("line {line_no}: expected a quoted string"));
    };
    if inner
        .bytes()
        .any(|byte| byte.is_ascii_control() || matches!(byte, b'"' | b'\\'))
    {
        return Err(format!("line {line_no}: unsupported string character"));
    }
    Ok(inner.to_string())
}

fn parse_prefix(value: &str, line_no: usize) -> Result<u8, String> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!(
            "line {line_no}: `network.static.prefix` must be an integer"
        ));
    }
    let prefix: u16 = value
        .parse()
        .map_err(|_| format!("line {line_no}: `network.static.prefix` is too large"))?;
    if prefix > 32 {
        return Err(format!(
            "line {line_no}: `network.static.prefix` must be between 0 and 32"
        ));
    }
    Ok(prefix as u8)
}

fn parse_ipv4(value: &str, line_no: usize) -> Result<[u8; 4], String> {
    let mut octets = [0u8; 4];
    let mut parts = value.split('.');
    for octet in &mut octets {
        let part = parts
            .next()
            .ok_or_else(|| format!("line {line_no}: `{value}` is not an IPv4 address"))?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("line {line_no}: `{value}` is not an IPv4 address"));
        }
        if part.len() > 1 && part.starts_with('0') {
            return Err(format!(
                "line {line_no}: `{value}` has a leading-zero octet"
            ));
        }
        let octet_value: u16 = part
            .parse()
            .map_err(|_| format!("line {line_no}: `{value}` is not an IPv4 address"))?;
        if octet_value > u16::from(u8::MAX) {
            return Err(format!("line {line_no}: `{value}` is not an IPv4 address"));
        }
        *octet = octet_value as u8;
    }
    if parts.next().is_some() {
        return Err(format!("line {line_no}: `{value}` is not an IPv4 address"));
    }
    Ok(octets)
}

fn parse_dns(value: &str, line_no: usize, prefix: &str) -> Result<Vec<[u8; 4]>, String> {
    let inner = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .ok_or_else(|| format!("line {line_no}: `{prefix}.dns` must be an array"))?;
    let mut servers = Vec::new();
    for entry in inner.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let text = parse_string(entry, line_no)?;
        let address = parse_ipv4(&text, line_no)?;
        if address == [0; 4] {
            return Err(format!(
                "line {line_no}: `{prefix}.dns` entries must not be 0.0.0.0"
            ));
        }
        servers.push(address);
    }
    if servers.is_empty() {
        return Err(format!(
            "line {line_no}: `{prefix}.dns` must not be empty"
        ));
    }
    Ok(servers)
}

#[cfg(test)]
#[path = "network_ut.rs"]
mod tests;
