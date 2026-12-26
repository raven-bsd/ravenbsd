// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The strict `[network]` configuration section and its atomic drop-in writer.
//!
//! `raven config` validates the same section through [`crate::schema`]; `raven net apply`
//! (K197) calls [`write_drop_in`] to publish a validated `/etc/raven/conf.d/network.toml`.
//! The netd service re-reads that file at boot, so the writer is the only authoring path.

use std::collections::BTreeMap;
use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::ConfigError;
use crate::node::Node;

/// The drop-in path, relative to the configuration root.
pub const NETWORK_DROP_IN: &str = "etc/raven/conf.d/network.toml";

/// Longest accepted hostname, matching `hostname` and `sysd`.
pub const HOSTNAME_MAX: usize = 64;

/// Interface name used by the legacy top-level `mode`/`static` keys.
pub const DEFAULT_WIRED_INTERFACE: &str = "eth0";

/// How an interface gets its IPv4 address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkMode {
    /// Keep the image's DHCP-first behaviour.
    Dhcp,
    /// Use the explicit address, prefix, gateway and DNS list.
    Static,
}

/// A static IPv4 configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticNetwork {
    /// Interface address.
    pub address: Ipv4Addr,
    /// Prefix length, `0..=32` (a static address must use `1..=32` in practice).
    pub prefix: u8,
    /// Default gateway; zero is never accepted.
    pub gateway: Option<Ipv4Addr>,
    /// DNS servers kept available to resolvd.
    pub dns: Vec<Ipv4Addr>,
}

/// Addressing configuration for one named interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceConfig {
    /// DHCP or static addressing.
    pub mode: NetworkMode,
    /// Static parameters; required when `mode` is [`NetworkMode::Static`].
    pub static_network: Option<StaticNetwork>,
}

impl InterfaceConfig {
    /// A DHCP interface with no static parameters.
    #[must_use]
    pub fn dhcp() -> Self {
        Self {
            mode: NetworkMode::Dhcp,
            static_network: None,
        }
    }

    /// Validate the cross-field rules for one interface.
    pub fn validate(&self, name: &str) -> Result<(), String> {
        validate_interface_name(name)?;
        match (self.mode, &self.static_network) {
            (NetworkMode::Static, None) => Err(format!(
                "`network.interface.{name}.mode` is `static` but `network.interface.{name}.static.address` is missing"
            )),
            (NetworkMode::Static, Some(static_network)) => {
                validate_static(static_network, &format!("network.interface.{name}.static"))
            }
            (NetworkMode::Dhcp, Some(static_network)) => {
                validate_static(static_network, &format!("network.interface.{name}.static"))
            }
            (NetworkMode::Dhcp, None) => Ok(()),
        }
    }
}

/// A validated `[network]` section with per-interface addressing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkConfig {
    /// Negotiate MPTCP on ordinary TCP sockets.
    pub mptcp: bool,
    /// Configured hostname, applied through `sysd` at boot.
    pub hostname: Option<String>,
    /// Per-interface addressing by interface name.
    pub interfaces: BTreeMap<String, InterfaceConfig>,
}

impl NetworkConfig {
    /// A DHCP configuration for the wired interface with an optional hostname.
    #[must_use]
    pub fn dhcp(hostname: Option<String>) -> Self {
        let mut interfaces = BTreeMap::new();
        interfaces.insert(DEFAULT_WIRED_INTERFACE.to_owned(), InterfaceConfig::dhcp());
        Self {
            mptcp: true,
            hostname,
            interfaces,
        }
    }

    /// A static configuration for the wired interface.
    #[must_use]
    pub fn statically(
        hostname: Option<String>,
        address: Ipv4Addr,
        prefix: u8,
        gateway: Option<Ipv4Addr>,
        dns: Vec<Ipv4Addr>,
    ) -> Self {
        let mut interfaces = BTreeMap::new();
        interfaces.insert(
            DEFAULT_WIRED_INTERFACE.to_owned(),
            InterfaceConfig {
                mode: NetworkMode::Static,
                static_network: Some(StaticNetwork {
                    address,
                    prefix,
                    gateway,
                    dns,
                }),
            },
        );
        Self {
            mptcp: true,
            hostname,
            interfaces,
        }
    }

    /// Addressing for one interface, when explicitly configured.
    #[must_use]
    pub fn interface(&self, name: &str) -> Option<&InterfaceConfig> {
        self.interfaces.get(name)
    }

    /// Validate the cross-field rules that a single node cannot check.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(hostname) = &self.hostname {
            validate_hostname(hostname)?;
        }
        for (name, interface) in &self.interfaces {
            interface.validate(name)?;
        }
        Ok(())
    }

    /// Convert the section to a configuration node.
    #[must_use]
    pub fn to_node(&self) -> Node {
        let mut network = BTreeMap::new();
        if !self.mptcp {
            network.insert("mptcp".to_string(), Node::Bool(false));
        }
        if let Some(hostname) = &self.hostname {
            network.insert("hostname".to_string(), Node::String(hostname.clone()));
        }
        if !self.interfaces.is_empty() {
            let mut interfaces = BTreeMap::new();
            for (name, interface) in &self.interfaces {
                let mut table = BTreeMap::new();
                table.insert(
                    "mode".to_string(),
                    Node::String(mode_name(interface.mode).to_string()),
                );
                if let Some(static_network) = &interface.static_network {
                    table.insert("static".to_string(), static_to_node(static_network));
                }
                interfaces.insert(name.clone(), Node::Table(table));
            }
            network.insert("interface".to_string(), Node::Table(interfaces));
        }
        Node::Table(network)
    }

    /// Render the section as the drop-in TOML text.
    #[must_use]
    pub fn render(&self) -> String {
        let mut text = String::from("[network]\n");
        if !self.mptcp {
            text.push_str("mptcp = false\n");
        }
        if let Some(hostname) = &self.hostname {
            text.push_str(&format!("hostname = \"{hostname}\"\n"));
        }
        for (name, interface) in &self.interfaces {
            text.push_str(&format!("\n[network.interface.{name}]\n"));
            text.push_str(&format!(
                "mode = \"{}\"\n",
                mode_name(interface.mode)
            ));
            if let Some(static_network) = &interface.static_network {
                text.push_str(&format!("\n[network.interface.{name}.static]\n"));
                text.push_str(&format!("address = \"{}\"\n", static_network.address));
                text.push_str(&format!("prefix = {}\n", static_network.prefix));
                if let Some(gateway) = static_network.gateway {
                    text.push_str(&format!("gateway = \"{gateway}\"\n"));
                }
                if !static_network.dns.is_empty() {
                    let servers: Vec<String> = static_network
                        .dns
                        .iter()
                        .map(|server| format!("\"{server}\""))
                        .collect();
                    text.push_str(&format!("dns = [{}]\n", servers.join(", ")));
                }
            }
        }
        text
    }
}

fn mode_name(mode: NetworkMode) -> &'static str {
    match mode {
        NetworkMode::Dhcp => "dhcp",
        NetworkMode::Static => "static",
    }
}

fn mode_from_name(value: &str) -> Result<NetworkMode, String> {
    match value {
        "dhcp" => Ok(NetworkMode::Dhcp),
        "static" => Ok(NetworkMode::Static),
        _ => Err(String::from("mode must be `dhcp` or `static`")),
    }
}

fn static_to_node(static_network: &StaticNetwork) -> Node {
    let mut table = BTreeMap::new();
    table.insert(
        "address".to_string(),
        Node::String(static_network.address.to_string()),
    );
    table.insert(
        "prefix".to_string(),
        Node::Integer(i64::from(static_network.prefix)),
    );
    if let Some(gateway) = static_network.gateway {
        table.insert("gateway".to_string(), Node::String(gateway.to_string()));
    }
    if !static_network.dns.is_empty() {
        table.insert(
            "dns".to_string(),
            Node::Array(
                static_network
                    .dns
                    .iter()
                    .map(|server| Node::String(server.to_string()))
                    .collect(),
            ),
        );
    }
    Node::Table(table)
}

/// Parse a `[network]` node into [`NetworkConfig`].
///
/// The legacy top-level `mode`/`static` keys remain accepted and map to [`DEFAULT_WIRED_INTERFACE`].
pub fn from_node(node: &Node) -> Result<NetworkConfig, String> {
    let table = node
        .as_table()
        .ok_or_else(|| String::from("`network` must be a table"))?;
    let mut hostname = None;
    let mut legacy_mode = None;
    let mut legacy_static = None;
    let mut mptcp = true;
    let mut interfaces = BTreeMap::new();
    for (key, value) in table {
        match key.as_str() {
            "mptcp" => {
                mptcp = value
                    .as_bool()
                    .ok_or_else(|| String::from("`network.mptcp` must be boolean"))?
            }
            "hostname" => {
                let name = value
                    .as_str()
                    .ok_or_else(|| String::from("`network.hostname` must be a string"))?;
                validate_hostname(name)?;
                hostname = Some(name.to_string());
            }
            "mode" => {
                let value = value
                    .as_str()
                    .ok_or_else(|| String::from("`network.mode` must be a string"))?;
                legacy_mode = Some(
                    mode_from_name(value)
                        .map_err(|_| String::from("`network.mode` must be `dhcp` or `static`"))?,
                );
            }
            "static" => legacy_static = Some(parse_static(value, "network.static")?),
            "interface" => {
                let interfaces_node = value
                    .as_table()
                    .ok_or_else(|| String::from("`network.interface` must be a table"))?;
                for (name, interface_node) in interfaces_node {
                    validate_interface_name(name)?;
                    let interface = parse_interface(name, interface_node)?;
                    interfaces.insert(name.clone(), interface);
                }
            }
            other => {
                return Err(format!("unknown configuration key `network.{other}`"));
            }
        }
    }
    if legacy_mode.is_some() || legacy_static.is_some() {
        if legacy_mode.is_none() {
            return Err(String::from(
                "`network.mode` is required when `network.static` is present",
            ));
        }
        if interfaces.contains_key(DEFAULT_WIRED_INTERFACE) {
            return Err(format!(
                "legacy `network.mode`/`network.static` conflicts with `[network.interface.{DEFAULT_WIRED_INTERFACE}]`"
            ));
        }
        interfaces.insert(
            DEFAULT_WIRED_INTERFACE.to_owned(),
            InterfaceConfig {
                mode: legacy_mode.expect("checked above"),
                static_network: legacy_static,
            },
        );
    }
    let config = NetworkConfig {
        mptcp,
        hostname,
        interfaces,
    };
    config.validate()?;
    Ok(config)
}

fn parse_interface(name: &str, node: &Node) -> Result<InterfaceConfig, String> {
    let table = node
        .as_table()
        .ok_or_else(|| format!("`network.interface.{name}` must be a table"))?;
    let mut mode = None;
    let mut static_network = None;
    for (key, value) in table {
        match key.as_str() {
            "mode" => {
                let value = value
                    .as_str()
                    .ok_or_else(|| format!("`network.interface.{name}.mode` must be a string"))?;
                mode = Some(mode_from_name(value).map_err(|_| {
                    format!("`network.interface.{name}.mode` must be `dhcp` or `static`")
                })?);
            }
            "static" => {
                static_network = Some(parse_static(
                    value,
                    &format!("network.interface.{name}.static"),
                )?)
            }
            other => {
                return Err(format!(
                    "unknown configuration key `network.interface.{name}.{other}`"
                ));
            }
        }
    }
    let mode = mode.ok_or_else(|| format!("`network.interface.{name}.mode` is required"))?;
    Ok(InterfaceConfig {
        mode,
        static_network,
    })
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

/// Validate one `[network]` node and attach its file to any error.
pub fn validate_node(file: &Path, node: &Node) -> Result<(), ConfigError> {
    from_node(node)
        .map(|_| ())
        .map_err(|message| ConfigError::file(file, message).with_key("network"))
}

/// Atomically write the validated drop-in below `root`, creating `conf.d`.
pub fn write_drop_in(root: &Path, config: &NetworkConfig) -> Result<PathBuf, ConfigError> {
    config
        .validate()
        .map_err(|message| ConfigError::file(NETWORK_DROP_IN, message))?;
    let path = root.join(NETWORK_DROP_IN);
    let directory = path
        .parent()
        .ok_or_else(|| ConfigError::file(&path, "drop-in path has no parent"))?;
    fs::create_dir_all(directory).map_err(|error| {
        ConfigError::file(
            directory,
            format!("cannot create drop-in directory: {error}"),
        )
    })?;
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temporary = directory.join(format!(".network.toml.tmp.{}.{unique}", std::process::id()));
    fs::write(&temporary, config.render())
        .map_err(|error| ConfigError::file(&temporary, format!("cannot write: {error}")))?;
    fs::rename(&temporary, &path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        ConfigError::file(&path, format!("cannot replace: {error}"))
    })?;
    Ok(path)
}

fn parse_static(node: &Node, prefix: &str) -> Result<StaticNetwork, String> {
    let table = node
        .as_table()
        .ok_or_else(|| format!("`{prefix}` must be a table"))?;
    let mut address = None;
    let mut prefix_len = None;
    let mut gateway = None;
    let mut dns = Vec::new();
    for (key, value) in table {
        match key.as_str() {
            "address" => address = Some(parse_address(value, prefix)?),
            "prefix" => {
                let number = value
                    .as_i64()
                    .ok_or_else(|| format!("`{prefix}.prefix` must be an integer"))?;
                if !(0..=32).contains(&number) {
                    return Err(format!("`{prefix}.prefix` must be between 0 and 32"));
                }
                prefix_len = Some(number as u8);
            }
            "gateway" => gateway = Some(parse_gateway(value, prefix)?),
            "dns" => dns = parse_dns(value, prefix)?,
            other => {
                return Err(format!("unknown configuration key `{prefix}.{other}`"));
            }
        }
    }
    let address =
        address.ok_or_else(|| format!("`{prefix}.address` is required"))?;
    let prefix_len =
        prefix_len.ok_or_else(|| format!("`{prefix}.prefix` is required"))?;
    let static_network = StaticNetwork {
        address,
        prefix: prefix_len,
        gateway,
        dns,
    };
    validate_static(&static_network, prefix)?;
    Ok(static_network)
}

fn validate_static(static_network: &StaticNetwork, prefix: &str) -> Result<(), String> {
    if static_network.prefix > 32 {
        return Err(format!("`{prefix}.prefix` must be between 0 and 32"));
    }
    if static_network.address.is_unspecified() {
        return Err(format!("`{prefix}.address` must not be 0.0.0.0"));
    }
    if let Some(gateway) = static_network.gateway
        && gateway.is_unspecified()
    {
        return Err(format!("`{prefix}.gateway` must not be 0.0.0.0"));
    }
    if static_network.dns.iter().any(Ipv4Addr::is_unspecified) {
        return Err(format!("`{prefix}.dns` entries must not be 0.0.0.0"));
    }
    Ok(())
}

fn parse_address(node: &Node, prefix: &str) -> Result<Ipv4Addr, String> {
    let value = node
        .as_str()
        .ok_or_else(|| format!("`{prefix}.address` must be a string"))?;
    value
        .parse()
        .map_err(|_| format!("`{prefix}.address` is not an IPv4 address: `{value}`"))
}

fn parse_gateway(node: &Node, prefix: &str) -> Result<Ipv4Addr, String> {
    let value = node
        .as_str()
        .ok_or_else(|| format!("`{prefix}.gateway` must be a string"))?;
    if value.trim().is_empty() {
        return Err(format!("`{prefix}.gateway` must not be empty or zero"));
    }
    let address: Ipv4Addr = value
        .parse()
        .map_err(|_| format!("`{prefix}.gateway` is not an IPv4 address: `{value}`"))?;
    if address.is_unspecified() {
        return Err(format!("`{prefix}.gateway` must not be 0.0.0.0"));
    }
    Ok(address)
}

fn parse_dns(node: &Node, prefix: &str) -> Result<Vec<Ipv4Addr>, String> {
    let values = node
        .as_array()
        .ok_or_else(|| format!("`{prefix}.dns` must be an array"))?;
    if values.is_empty() {
        return Err(format!("`{prefix}.dns` must not be empty"));
    }
    let mut servers = Vec::with_capacity(values.len());
    for value in values {
        let text = value
            .as_str()
            .ok_or_else(|| format!("`{prefix}.dns` entries must be strings"))?;
        let server: Ipv4Addr = text
            .parse()
            .map_err(|_| format!("`{prefix}.dns` entry is not an IPv4 address: `{text}`"))?;
        if server.is_unspecified() {
            return Err(format!("`{prefix}.dns` entries must not be 0.0.0.0"));
        }
        servers.push(server);
    }
    Ok(servers)
}

/// A hostname is bounded, printable and free of TOML/path delimiters.
pub fn validate_hostname(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err(String::from("`network.hostname` must not be empty"));
    }
    if name.len() > HOSTNAME_MAX {
        return Err(format!(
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

#[cfg(test)]
#[path = "network_ut.rs"]
mod tests;
