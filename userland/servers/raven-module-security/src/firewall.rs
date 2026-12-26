// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Visual firewall rule model, validation and text conversion.
//!
//! The Security module edits a small set of user-facing rule fields. This module
//! keeps that model independent from the setup protocol: it converts existing
//! configurations into visual rules, builds the restricted rule syntax consumed
//! by `netd`, and converts editor forms to typed rules.

use std::fmt;

use serde::{Deserialize, Serialize};

use raven_pfctl::ast::{
    Action as PfAction, AddrPortSpec, AddressFamily, HostAddr, IfaceRef, Policy as PfPolicy,
    PortSpec, Protocol as PfProtocol, Rule as PfRule, StateMode, Statement, is_address_literal,
};

/// Message shown when the firewall configuration cannot be used safely.
pub const BROKEN_MESSAGE: &str = "pf.conf is broken";
/// Managed marker written while the whole firewall is disabled.
pub const DISABLED_MARKER: &str = "# raven-setup: firewall disabled";
const DISABLED_BYPASS: &str = "pass quick from any to any no state";

/// Action choices shown in the rule editor.
pub const ACTION_OPTIONS: [&str; 2] = ["Allow", "Block"];
/// Direction choices shown in the rule editor.
pub const DIRECTION_OPTIONS: [&str; 3] = ["Incoming", "Outgoing", "Both"];
/// Network choices shown in the rule editor.
pub const NETWORK_OPTIONS: [&str; 4] = ["Any interface", "Wired", "Wi-Fi", "Loopback"];
/// Service choices shown in the rule editor.
pub const SERVICE_OPTIONS: [&str; 10] = [
    "Any traffic",
    "SSH",
    "HTTP",
    "HTTPS",
    "DNS",
    "NTP",
    "DHCP",
    "Ping",
    "Custom TCP port",
    "Custom UDP port",
];

/// Whether matching traffic is allowed or blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleAction {
    /// Allow matching traffic.
    Allow,
    /// Block matching traffic.
    Block,
}

/// Traffic direction covered by a rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleDirection {
    /// Traffic arriving at this computer.
    Incoming,
    /// Traffic leaving this computer.
    Outgoing,
    /// Traffic in either direction.
    Both,
}

/// Network interface class a rule applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleNetwork {
    /// Every interface.
    Any,
    /// Wired Ethernet (`eth0`).
    Wired,
    /// Wireless Ethernet (`wlan0`).
    Wireless,
    /// Loopback (`lo`).
    Loopback,
}

/// Service selector for a visual firewall rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleService {
    /// Any protocol and port.
    Any,
    /// TCP destination port 22.
    Ssh,
    /// TCP destination port 80.
    Http,
    /// TCP destination port 443.
    Https,
    /// UDP destination port 53.
    Dns,
    /// UDP destination port 123.
    Ntp,
    /// UDP client/server ports 68 and 67.
    Dhcp,
    /// ICMP.
    Ping,
    /// Custom TCP destination port, or any TCP port when absent.
    CustomTcp,
    /// Custom UDP destination port, or any UDP port when absent.
    CustomUdp,
}

/// Firewall document: whole-firewall switch plus visual rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallDocument {
    /// Whether filtering is enabled.
    pub enabled: bool,
    /// Visual firewall rules.
    pub rules: Vec<FirewallRule>,
}

/// One user-facing firewall rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallRule {
    /// Allow or block matching traffic.
    pub action: RuleAction,
    /// Traffic direction.
    pub direction: RuleDirection,
    /// Interface class.
    pub network: RuleNetwork,
    /// Service preset or custom transport.
    pub service: RuleService,
    /// Custom destination port, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Optional source address/network; `None` means anywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Optional destination address/network; `None` means anywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

impl RuleAction {
    fn parse(label: &str) -> Result<Self, String> {
        match label {
            "Allow" => Ok(Self::Allow),
            "Block" => Ok(Self::Block),
            _ => Err("Action must be Allow or Block.".to_owned()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Allow => "Allow",
            Self::Block => "Block",
        }
    }
}

impl RuleDirection {
    fn parse(label: &str) -> Result<Self, String> {
        match label {
            "Incoming" => Ok(Self::Incoming),
            "Outgoing" => Ok(Self::Outgoing),
            "Both" => Ok(Self::Both),
            _ => Err("Direction must be Incoming, Outgoing or Both.".to_owned()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Incoming => "Incoming",
            Self::Outgoing => "Outgoing",
            Self::Both => "Both",
        }
    }
}

impl RuleNetwork {
    fn parse(label: &str) -> Result<Self, String> {
        match label {
            "Any interface" => Ok(Self::Any),
            "Wired" => Ok(Self::Wired),
            "Wi-Fi" => Ok(Self::Wireless),
            "Loopback" => Ok(Self::Loopback),
            _ => Err("Network must be Any interface, Wired, Wi-Fi or Loopback.".to_owned()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Any => "Any interface",
            Self::Wired => "Wired",
            Self::Wireless => "Wi-Fi",
            Self::Loopback => "Loopback",
        }
    }

    fn short_label(self) -> &'static str {
        match self {
            Self::Any => "Any",
            Self::Wired => "Wired",
            Self::Wireless => "Wi-Fi",
            Self::Loopback => "Loopback",
        }
    }

    fn interface_name(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::Wired => Some("eth0"),
            Self::Wireless => Some("wlan0"),
            Self::Loopback => Some("lo"),
        }
    }

    fn from_interface_name(name: &str) -> Result<Self, String> {
        match name {
            "any" => Ok(Self::Any),
            "eth0" => Ok(Self::Wired),
            "wlan0" => Ok(Self::Wireless),
            "lo" => Ok(Self::Loopback),
            _ => Err(format!("unsupported interface `{name}`")),
        }
    }
}

impl RuleService {
    fn parse(label: &str) -> Result<Self, String> {
        match label {
            "Any traffic" => Ok(Self::Any),
            "SSH" => Ok(Self::Ssh),
            "HTTP" => Ok(Self::Http),
            "HTTPS" => Ok(Self::Https),
            "DNS" => Ok(Self::Dns),
            "NTP" => Ok(Self::Ntp),
            "DHCP" => Ok(Self::Dhcp),
            "Ping" => Ok(Self::Ping),
            "Custom TCP port" => Ok(Self::CustomTcp),
            "Custom UDP port" => Ok(Self::CustomUdp),
            _ => Err("Service is not supported.".to_owned()),
        }
    }

    fn form_label(self) -> &'static str {
        match self {
            Self::Any => "Any traffic",
            Self::Ssh => "SSH",
            Self::Http => "HTTP",
            Self::Https => "HTTPS",
            Self::Dns => "DNS",
            Self::Ntp => "NTP",
            Self::Dhcp => "DHCP",
            Self::Ping => "Ping",
            Self::CustomTcp => "Custom TCP port",
            Self::CustomUdp => "Custom UDP port",
        }
    }

    fn is_custom(self) -> bool {
        matches!(self, Self::CustomTcp | Self::CustomUdp)
    }
}

impl FirewallRule {
    /// User-facing action label.
    pub fn action_label(&self) -> &'static str {
        self.action.label()
    }

    /// User-facing direction label.
    pub fn direction_label(&self) -> &'static str {
        self.direction.label()
    }

    /// Compact direction label for the rule table.
    pub fn direction_short_label(&self) -> &'static str {
        match self.direction {
            RuleDirection::Incoming => "In",
            RuleDirection::Outgoing => "Out",
            RuleDirection::Both => "Both",
        }
    }

    /// User-facing interface label.
    pub fn network_label(&self) -> &'static str {
        self.network.label()
    }

    /// Compact interface label for the rule table.
    pub fn network_short_label(&self) -> &'static str {
        self.network.short_label()
    }

    /// Compact service summary for the rule table.
    pub fn table_service_label(&self) -> String {
        if self.service == RuleService::Any {
            "Any".to_owned()
        } else {
            self.service_label()
        }
    }

    /// Service summary used in prose.
    pub fn service_label(&self) -> String {
        match self.service {
            RuleService::Any => "Any traffic".to_owned(),
            RuleService::Ssh => "SSH".to_owned(),
            RuleService::Http => "HTTP".to_owned(),
            RuleService::Https => "HTTPS".to_owned(),
            RuleService::Dns => "DNS".to_owned(),
            RuleService::Ntp => "NTP".to_owned(),
            RuleService::Dhcp => "DHCP".to_owned(),
            RuleService::Ping => "Ping".to_owned(),
            RuleService::CustomTcp => match self.port {
                Some(port) => format!("TCP {port}"),
                None => "TCP (all ports)".to_owned(),
            },
            RuleService::CustomUdp => match self.port {
                Some(port) => format!("UDP {port}"),
                None => "UDP (all ports)".to_owned(),
            },
        }
    }

    /// Compact source/destination summary for the rule table.
    pub fn addresses_label(&self) -> String {
        match (&self.source, &self.destination) {
            (None, None) => "Anywhere".to_owned(),
            (source, destination) => format!(
                "{} → {}",
                source.as_deref().unwrap_or("Anywhere"),
                destination.as_deref().unwrap_or("Anywhere")
            ),
        }
    }

    /// Friendly rule description used in plan previews and delete confirmation.
    pub fn summary(&self) -> String {
        let direction = match self.direction {
            RuleDirection::Incoming => "incoming",
            RuleDirection::Outgoing => "outgoing",
            RuleDirection::Both => "both directions",
        };
        let network = match self.network {
            RuleNetwork::Any => "any interface",
            RuleNetwork::Wired => "Wired",
            RuleNetwork::Wireless => "Wi-Fi",
            RuleNetwork::Loopback => "Loopback",
        };
        let source = self.source.as_deref().unwrap_or("anywhere");
        let destination = self.destination.as_deref().unwrap_or("anywhere");
        format!(
            "{} {direction} {} on {network}, from {source} to {destination}",
            self.action_label(),
            self.service_label(),
        )
    }
}

/// Editable text values for one rule dialog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleForm {
    /// Selected action label.
    pub action: String,
    /// Selected direction label.
    pub direction: String,
    /// Selected network label.
    pub network: String,
    /// Selected service label.
    pub service: String,
    /// Custom port text, or empty.
    pub port: String,
    /// Source address text, or empty.
    pub source: String,
    /// Destination address text, or empty.
    pub destination: String,
}

impl Default for RuleForm {
    fn default() -> Self {
        Self {
            action: "Allow".to_owned(),
            direction: "Incoming".to_owned(),
            network: "Any interface".to_owned(),
            service: "SSH".to_owned(),
            port: String::new(),
            source: String::new(),
            destination: String::new(),
        }
    }
}

impl RuleForm {
    /// Convert a stored rule into editable form values.
    pub fn from_rule(rule: &FirewallRule) -> Self {
        Self {
            action: rule.action.label().to_owned(),
            direction: rule.direction.label().to_owned(),
            network: rule.network.label().to_owned(),
            service: rule.service.form_label().to_owned(),
            port: rule.port.map(|port| port.to_string()).unwrap_or_default(),
            source: rule.source.clone().unwrap_or_default(),
            destination: rule.destination.clone().unwrap_or_default(),
        }
    }

    /// Apply one partial editor field update.
    pub fn apply_argument(&mut self, key: &str, value: &str) -> Result<(), String> {
        match key {
            "action" => {
                RuleAction::parse(value)?;
                self.action = value.to_owned();
            }
            "direction" => {
                RuleDirection::parse(value)?;
                self.direction = value.to_owned();
            }
            "network" => {
                RuleNetwork::parse(value)?;
                self.network = value.to_owned();
            }
            "service" => {
                let service = RuleService::parse(value)?;
                self.service = value.to_owned();
                if !service.is_custom() {
                    self.port.clear();
                }
            }
            "port" => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    validate_port_text(trimmed)?;
                }
                self.port = trimmed.to_owned();
            }
            "source" => {
                self.source = validate_address_text(value, "From")?;
            }
            "destination" => {
                self.destination = validate_address_text(value, "To")?;
            }
            other => return Err(format!("unknown rule field `{other}`")),
        }
        Ok(())
    }

    /// Validate the form and build a typed rule.
    pub fn to_rule(&self) -> Result<FirewallRule, String> {
        let action = RuleAction::parse(&self.action)?;
        let direction = RuleDirection::parse(&self.direction)?;
        let network = RuleNetwork::parse(&self.network)?;
        let service = RuleService::parse(&self.service)?;
        let port_text = self.port.trim();
        if !service.is_custom() && !port_text.is_empty() {
            return Err(
                "Port is only used for Custom TCP port or Custom UDP port; clear it or choose a custom service."
                    .to_owned(),
            );
        }
        let port = if service.is_custom() && !port_text.is_empty() {
            Some(validate_port_text(port_text)?)
        } else {
            None
        };
        let source = optional_address_text(&self.source, "From")?;
        let destination = optional_address_text(&self.destination, "To")?;
        if service == RuleService::Dhcp && direction == RuleDirection::Both {
            return Err("DHCP rules must be Incoming or Outgoing.".to_owned());
        }
        Ok(FirewallRule {
            action,
            direction,
            network,
            service,
            port,
            source,
            destination,
        })
    }
}

fn validate_port_text(text: &str) -> Result<u16, String> {
    let port = text
        .parse::<u16>()
        .map_err(|_| "Port must be a number from 1 to 65535.".to_owned())?;
    if port == 0 {
        return Err("Port must be a number from 1 to 65535.".to_owned());
    }
    Ok(port)
}

fn validate_address_text(value: &str, label: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || is_address_literal(trimmed) {
        Ok(trimmed.to_owned())
    } else {
        Err(format!(
            "{label} must be a single IP address or network (for example 192.168.1.10 or 192.168.1.0/24), or empty for anywhere."
        ))
    }
}

fn optional_address_text(value: &str, label: &str) -> Result<Option<String>, String> {
    let trimmed = validate_address_text(value, label)?;
    Ok((!trimmed.is_empty()).then_some(trimmed))
}

/// Serialize an enabled visual ruleset followed by the implicit final block-all rule.
///
/// The emitted syntax deliberately stays within the intersection accepted by
/// the `raven-pfctl` validator and `netd`'s `raven-pf` parser.
pub fn serialize_rules(rules: &[FirewallRule]) -> Result<String, String> {
    serialize_document(&FirewallDocument {
        enabled: true,
        rules: rules.to_vec(),
    })
}

/// Serialize the whole firewall switch and visual rules.
///
/// A disabled firewall keeps every saved rule after a stateless pass-all bypass, so it
/// passes traffic without consuming firewall state entries and can be re-enabled without
/// losing its rule list.
pub fn serialize_document(document: &FirewallDocument) -> Result<String, String> {
    let mut out = String::new();
    if !document.enabled {
        out.push_str(DISABLED_MARKER);
        out.push('\n');
        out.push_str(DISABLED_BYPASS);
        out.push('\n');
    }
    for rule in &document.rules {
        out.push_str(&serialize_rule(rule)?);
        out.push('\n');
    }
    out.push_str("block all\n");
    Ok(out)
}

fn serialize_rule(rule: &FirewallRule) -> Result<String, String> {
    if rule.service == RuleService::Dhcp && rule.direction == RuleDirection::Both {
        return Err("DHCP rules must be Incoming or Outgoing.".to_owned());
    }
    let mut line = String::new();
    line.push_str(match rule.action {
        RuleAction::Allow => "pass",
        RuleAction::Block => "block",
    });
    match rule.direction {
        RuleDirection::Incoming => line.push_str(" in"),
        RuleDirection::Outgoing => line.push_str(" out"),
        RuleDirection::Both => {}
    }
    line.push_str(" quick");
    if let Some(interface) = rule.network.interface_name() {
        line.push_str(" on ");
        line.push_str(interface);
    }

    let (protocol, source_port, destination_port) = match rule.service {
        RuleService::Any => (None, None, None),
        RuleService::Ssh => (Some("tcp"), None, Some(22)),
        RuleService::Http => (Some("tcp"), None, Some(80)),
        RuleService::Https => (Some("tcp"), None, Some(443)),
        RuleService::Dns => (Some("udp"), None, Some(53)),
        RuleService::Ntp => (Some("udp"), None, Some(123)),
        RuleService::Ping => (Some("icmp"), None, None),
        RuleService::Dhcp => match rule.direction {
            RuleDirection::Incoming => (Some("udp"), Some(67), Some(68)),
            RuleDirection::Outgoing => (Some("udp"), Some(68), Some(67)),
            RuleDirection::Both => {
                return Err("DHCP rules must be Incoming or Outgoing.".to_owned());
            }
        },
        RuleService::CustomTcp => (Some("tcp"), None, rule.port),
        RuleService::CustomUdp => (Some("udp"), None, rule.port),
    };
    if let Some(protocol) = protocol {
        line.push_str(" proto ");
        line.push_str(protocol);
    }
    let source = rule.source.as_deref().unwrap_or("any");
    let destination = rule.destination.as_deref().unwrap_or("any");
    line.push_str(" from ");
    line.push_str(source);
    if let Some(port) = source_port {
        line.push_str(&format!(" port {port}"));
    }
    line.push_str(" to ");
    line.push_str(destination);
    if let Some(port) = destination_port {
        line.push_str(&format!(" port {port}"));
    }
    if rule.action == RuleAction::Allow {
        line.push_str(" keep state");
    }
    Ok(line)
}

/// Parse an enabled configuration into visual rules.
///
/// A trailing catch-all block rule is the implicit default deny and is omitted.
/// Configurations using constructs outside the visual model are rejected so an
/// apply never silently discards externally authored firewall policy.
pub fn parse_rules(text: &str) -> Result<Vec<FirewallRule>, String> {
    Ok(parse_document(text)?.rules)
}

/// Parse a whole-firewall document.
///
/// A managed disabled marker is accepted only when followed by the exact stateless bypass
/// rule; the bypass is hidden from the visual rule list. Any mismatch is rejected as broken so
/// an externally edited file cannot silently appear disabled while filtering.
pub fn parse_document(text: &str) -> Result<FirewallDocument, String> {
    let disabled = text.lines().any(|line| line.trim() == DISABLED_MARKER);
    let config = raven_pfctl::parse_config(text).map_err(|error| error.display())?;
    let total = config.statements.len();
    let start = if disabled {
        let Some(Statement::Rule(rule)) = config.statements.first() else {
            return Err("disabled marker has no bypass rule".to_owned());
        };
        if !is_disabled_bypass(rule) {
            return Err("disabled marker does not match the bypass rule".to_owned());
        }
        1
    } else {
        0
    };
    let mut rules = Vec::new();
    for (index, statement) in config.statements.iter().enumerate().skip(start) {
        match statement {
            Statement::Rule(rule) => {
                if index + 1 == total && is_implicit_block_all(rule) {
                    continue;
                }
                rules.push(rule_from_definition(rule)?);
            }
            _ => {
                return Err(
                    "configuration contains statements outside the visual editor".to_owned(),
                );
            }
        }
    }
    Ok(FirewallDocument {
        enabled: !disabled,
        rules,
    })
}

fn is_disabled_bypass(rule: &PfRule) -> bool {
    matches!(rule.action, PfAction::Pass)
        && rule.quick
        && !rule.log
        && rule.direction.is_none()
        && rule.interface.is_none()
        && rule.af.is_none()
        && rule.proto.is_none()
        && rule.source.is_any()
        && rule.destination.is_any()
        && rule.flags.is_none()
        && matches!(rule.state, StateMode::None)
}

fn is_implicit_block_all(rule: &PfRule) -> bool {
    matches!(rule.action, PfAction::Block(PfPolicy::Drop))
        && rule.direction.is_none()
        && !rule.log
        && rule.interface.is_none()
        && rule.af.is_none()
        && rule.proto.is_none()
        && rule.source.is_any()
        && rule.destination.is_any()
        && rule.flags.is_none()
        && matches!(rule.state, StateMode::Default)
}

fn rule_from_definition(rule: &PfRule) -> Result<FirewallRule, String> {
    let action = match rule.action {
        PfAction::Pass => RuleAction::Allow,
        PfAction::Block(PfPolicy::Drop) => RuleAction::Block,
        _ => return Err("unsupported firewall action".to_owned()),
    };
    if rule.log || !rule.quick || rule.flags.is_some() {
        return Err("unsupported firewall rule options".to_owned());
    }
    match (action, rule.state) {
        (RuleAction::Allow, StateMode::Default | StateMode::Keep) => {}
        (RuleAction::Block, StateMode::Default) => {}
        _ => return Err("unsupported firewall state mode".to_owned()),
    }
    let direction = match rule.direction {
        None => RuleDirection::Both,
        Some(raven_pfctl::Direction::In) => RuleDirection::Incoming,
        Some(raven_pfctl::Direction::Out) => RuleDirection::Outgoing,
    };
    let network = match &rule.interface {
        None => RuleNetwork::Any,
        Some(IfaceRef {
            negative: false,
            name,
        }) => RuleNetwork::from_interface_name(name)?,
        Some(_) => return Err("negated interfaces are not supported".to_owned()),
    };
    match rule.af {
        None | Some(AddressFamily::Inet) => {}
        Some(AddressFamily::Inet6) => {
            return Err("explicit IPv6 family is not supported".to_owned());
        }
    }
    let (source, source_port) = endpoint(&rule.source)?;
    let (destination, destination_port) = endpoint(&rule.destination)?;
    let (service, port) =
        service_from_definition(rule.proto, source_port, destination_port, direction)?;
    Ok(FirewallRule {
        action,
        direction,
        network,
        service,
        port,
        source,
        destination,
    })
}

fn endpoint(spec: &AddrPortSpec) -> Result<(Option<String>, Option<u16>), String> {
    if spec.items.is_empty() {
        return Ok((None, None));
    }
    if spec.items.len() != 1 {
        return Err("address lists are not supported".to_owned());
    }
    let item = &spec.items[0];
    if item.negative {
        return Err("negated addresses are not supported".to_owned());
    }
    let address = match &item.address {
        HostAddr::Any => None,
        HostAddr::Literal(text) => Some(text.clone()),
        HostAddr::Table(_) => return Err("address tables are not supported".to_owned()),
    };
    let port = match &item.port {
        None => None,
        Some(PortSpec::Eq(port)) => Some(*port),
        Some(_) => return Err("port ranges and lists are not supported".to_owned()),
    };
    Ok((address, port))
}

fn service_from_definition(
    protocol: Option<PfProtocol>,
    source_port: Option<u16>,
    destination_port: Option<u16>,
    direction: RuleDirection,
) -> Result<(RuleService, Option<u16>), String> {
    match (protocol, source_port, destination_port) {
        (None, None, None) => Ok((RuleService::Any, None)),
        (Some(PfProtocol::Tcp), None, Some(22)) => Ok((RuleService::Ssh, None)),
        (Some(PfProtocol::Tcp), None, Some(80)) => Ok((RuleService::Http, None)),
        (Some(PfProtocol::Tcp), None, Some(443)) => Ok((RuleService::Https, None)),
        (Some(PfProtocol::Udp), None, Some(53)) => Ok((RuleService::Dns, None)),
        (Some(PfProtocol::Udp), None, Some(123)) => Ok((RuleService::Ntp, None)),
        (Some(PfProtocol::Udp), Some(67), Some(68)) if direction == RuleDirection::Incoming => {
            Ok((RuleService::Dhcp, None))
        }
        (Some(PfProtocol::Udp), Some(68), Some(67)) if direction == RuleDirection::Outgoing => {
            Ok((RuleService::Dhcp, None))
        }
        (Some(PfProtocol::Icmp), None, None) => Ok((RuleService::Ping, None)),
        (Some(PfProtocol::Tcp), None, port) => Ok((RuleService::CustomTcp, port)),
        (Some(PfProtocol::Udp), None, port) => Ok((RuleService::CustomUdp, port)),
        _ => Err("unsupported protocol or port combination".to_owned()),
    }
}

impl fmt::Display for RuleAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

#[cfg(test)]
#[path = "firewall_ut.rs"]
mod tests;
