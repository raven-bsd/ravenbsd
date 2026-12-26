// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the strict `[network]` schema and the atomic writer.

use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

static NEXT: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "raven-config-network-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn static_config() -> NetworkConfig {
    NetworkConfig::statically(
        Some(String::from("raven-static")),
        Ipv4Addr::new(10, 0, 2, 15),
        24,
        Some(Ipv4Addr::new(10, 0, 2, 2)),
        vec![Ipv4Addr::new(10, 0, 2, 3)],
    )
}

fn with_network_key(mut node: Node, key: &str, value: Node) -> Node {
    if let Node::Table(table) = &mut node {
        table.insert(key.to_string(), value);
    }
    node
}

fn with_interface_key(mut node: Node, name: &str, key: &str, value: Node) -> Node {
    if let Node::Table(table) = &mut node
        && let Some(Node::Table(interfaces)) = table.get_mut("interface")
        && let Some(Node::Table(interface)) = interfaces.get_mut(name)
    {
        interface.insert(key.to_string(), value);
    }
    node
}

fn with_static_key(mut node: Node, name: &str, key: &str, value: Node) -> Node {
    if let Node::Table(table) = &mut node
        && let Some(Node::Table(interfaces)) = table.get_mut("interface")
        && let Some(Node::Table(interface)) = interfaces.get_mut(name)
        && let Some(Node::Table(static_table)) = interface.get_mut("static")
    {
        static_table.insert(key.to_string(), value);
    }
    node
}

#[test]
fn tcp_policy_round_trips_without_changing_existing_defaults() {
    let default = NetworkConfig::dhcp(None);
    assert!(default.mptcp);
    let node = with_network_key(default.to_node(), "mptcp", Node::Bool(false));
    let parsed = from_node(&node).unwrap();
    assert!(!parsed.mptcp);
    assert_eq!(parsed.to_node(), node);
    assert!(parsed.render().contains("mptcp = false\n"));
    assert!(from_node(&with_network_key(node, "mptcp", Node::Integer(1))).is_err());
}

#[test]
fn static_section_round_trips_through_node_and_text() {
    let config = static_config();
    assert_eq!(from_node(&config.to_node()).unwrap(), config);
    let text = config.render();
    assert!(text.contains("[network]"));
    assert!(text.contains("hostname = \"raven-static\""));
    assert!(text.contains("[network.interface.eth0]"));
    assert!(text.contains("mode = \"static\""));
    assert!(text.contains("[network.interface.eth0.static]"));
    assert!(text.contains("address = \"10.0.2.15\""));
    assert!(text.contains("prefix = 24"));
    assert!(text.contains("gateway = \"10.0.2.2\""));
    assert!(text.contains("dns = [\"10.0.2.3\"]"));
}

#[test]
fn interfaces_are_independent_and_render_in_stable_order() {
    let mut config = static_config();
    config.interfaces.insert(
        "wlan0".to_owned(),
        InterfaceConfig {
            mode: NetworkMode::Dhcp,
            static_network: None,
        },
    );
    let parsed = from_node(&config.to_node()).unwrap();
    assert_eq!(parsed, config);
    assert_eq!(parsed.interface("eth0").unwrap().mode, NetworkMode::Static);
    assert_eq!(parsed.interface("wlan0").unwrap().mode, NetworkMode::Dhcp);
    let text = config.render();
    let eth0 = text.find("[network.interface.eth0]").unwrap();
    let wlan0 = text.find("[network.interface.wlan0]").unwrap();
    assert!(eth0 < wlan0);
    assert!(text.contains("[network.interface.wlan0]\nmode = \"dhcp\""));
}

#[test]
fn dhcp_section_is_valid_without_static_parameters() {
    let config = NetworkConfig::dhcp(Some(String::from("raven")));
    assert_eq!(from_node(&config.to_node()).unwrap(), config);
    assert!(config.render().contains("mode = \"dhcp\""));
}

#[test]
fn dhcp_mode_may_carry_but_ignores_static_values() {
    let mut interfaces = BTreeMap::new();
    interfaces.insert(
        "eth0".to_owned(),
        InterfaceConfig {
            mode: NetworkMode::Dhcp,
            static_network: static_config().interface("eth0").unwrap().static_network.clone(),
        },
    );
    let config = NetworkConfig {
        mptcp: true,
        hostname: None,
        interfaces,
    };
    let parsed = from_node(&config.to_node()).unwrap();
    assert_eq!(parsed.interface("eth0").unwrap().mode, NetworkMode::Dhcp);
    assert_eq!(
        parsed
            .interface("eth0")
            .unwrap()
            .static_network
            .as_ref()
            .unwrap()
            .address,
        Ipv4Addr::new(10, 0, 2, 15)
    );
}

#[test]
fn static_mode_requires_an_address() {
    let mut interfaces = BTreeMap::new();
    interfaces.insert(
        "eth0".to_owned(),
        InterfaceConfig {
            mode: NetworkMode::Static,
            static_network: None,
        },
    );
    let config = NetworkConfig {
        mptcp: true,
        hostname: None,
        interfaces,
    };
    let error = from_node(&config.to_node()).unwrap_err();
    assert!(error.contains("static"));
    assert!(error.contains("address"));
}

#[test]
fn legacy_top_level_schema_maps_to_eth0() {
    let mut table = BTreeMap::new();
    table.insert("mode".to_owned(), Node::String("static".to_owned()));
    let mut static_table = BTreeMap::new();
    static_table.insert(
        "address".to_owned(),
        Node::String("10.0.2.15".to_owned()),
    );
    static_table.insert("prefix".to_owned(), Node::Integer(24));
    table.insert("static".to_owned(), Node::Table(static_table));
    let node = Node::Table(table);
    let config = from_node(&node).unwrap();
    assert_eq!(config.interface("eth0").unwrap().mode, NetworkMode::Static);
    assert_eq!(
        config.interface("eth0").unwrap().static_network.as_ref().unwrap().address,
        Ipv4Addr::new(10, 0, 2, 15)
    );
    let rendered = config.render();
    assert!(rendered.contains("[network.interface.eth0]"));
    assert!(rendered.contains("[network.interface.eth0.static]"));
    assert_eq!(from_node(&config.to_node()).unwrap(), config);
}

#[test]
fn legacy_and_explicit_eth0_cannot_be_combined() {
    let mut config = NetworkConfig::dhcp(None);
    config.interfaces.insert("wlan0".to_owned(), InterfaceConfig::dhcp());
    let mut node = config.to_node();
    node = with_network_key(node, "mode", Node::String("dhcp".to_owned()));
    assert!(from_node(&node).unwrap_err().contains("conflicts"));
}

#[test]
fn empty_and_zero_gateway_are_rejected() {
    let mut config = static_config();
    config
        .interfaces
        .get_mut("eth0")
        .unwrap()
        .static_network
        .as_mut()
        .unwrap()
        .gateway = Some(Ipv4Addr::UNSPECIFIED);
    assert!(config.validate().is_err());

    let node = with_static_key(
        static_config().to_node(),
        "eth0",
        "gateway",
        Node::String(String::new()),
    );
    assert!(from_node(&node).is_err());

    let node = with_static_key(
        static_config().to_node(),
        "eth0",
        "gateway",
        Node::String(String::from("0.0.0.0")),
    );
    assert!(from_node(&node).is_err());
}

#[test]
fn unknown_keys_and_bad_values_are_rejected() {
    let node = with_network_key(
        NetworkConfig::dhcp(None).to_node(),
        "nope",
        Node::Integer(1),
    );
    assert!(from_node(&node).unwrap_err().contains("unknown"));

    let node = with_interface_key(
        NetworkConfig::dhcp(None).to_node(),
        "eth0",
        "mode",
        Node::String(String::from("auto")),
    );
    assert!(from_node(&node).unwrap_err().contains("dhcp"));

    let node = with_interface_key(
        NetworkConfig::dhcp(None).to_node(),
        "eth0",
        "nope",
        Node::Bool(true),
    );
    assert!(from_node(&node).unwrap_err().contains("unknown"));

    let mut config = static_config();
    config
        .interfaces
        .get_mut("eth0")
        .unwrap()
        .static_network
        .as_mut()
        .unwrap()
        .prefix = 33;
    assert!(config.validate().is_err());

    let mut config = static_config();
    config.hostname = Some(String::from("bad name"));
    assert!(config.validate().is_err());
}

#[test]
fn interface_names_are_validated() {
    let mut config = NetworkConfig::dhcp(None);
    config.interfaces.insert(String::from("bad name"), InterfaceConfig::dhcp());
    assert!(config.validate().is_err());
    let mut node = NetworkConfig::dhcp(None).to_node();
    if let Node::Table(table) = &mut node
        && let Some(Node::Table(interfaces)) = table.get_mut("interface")
    {
        interfaces.insert(String::from("bad name"), Node::Table(BTreeMap::new()));
    }
    let error = from_node(&node).unwrap_err();
    assert!(error.contains("interface"));
}

#[test]
fn writer_is_atomic_and_creates_the_drop_in_directory() {
    let root = TempDir::new("writer");
    let path = write_drop_in(root.path(), &static_config()).unwrap();
    assert_eq!(path, root.path().join(NETWORK_DROP_IN));
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("mode = \"static\""));
    let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty());
}
