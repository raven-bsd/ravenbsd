// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::{Value, json};

use super::{CAP_ASSET, asset, changes, components, overview, relationships, software};
use crate::asset::AssetMetadata;
use crate::model::{Ci, CmdbDiff, CmdbHistory, CmdbHistoryEntry, CmdbInventory, CmdbSnapshot};
use raven_setup::session::ViewNode;

fn sample_inventory(serial: &str) -> CmdbInventory {
    let mut inv = CmdbInventory::new("2026-01-02T03:04:05Z");
    inv.add_ci(
        Ci::new(
            "system:host",
            "system",
            "raven",
            "sys:",
            "2026-01-02T03:04:05Z",
        )
        .with("Hostname", "raven", "sys:")
        .with("Architecture", "x86_64", "sys:uname")
        .with("Machine ID", "0123456789abcdef", "/etc/machine-id")
        .with("Kernel", "RavenBSD 0.1", "sys:")
        .with("Kernel build", "RavenBSD 0.1 #1", "sys:"),
    );
    inv.add_ci(
        Ci::new(
            "os:image",
            "operating_system",
            "RavenBSD",
            "/etc/os-release",
            "2026-01-02T03:04:05Z",
        )
        .with("Name", "RavenBSD", "/etc/os-release")
        .with("Version", "0.1", "/etc/os-release"),
    );
    inv.add_ci(
        Ci::new(
            "board:main",
            "board",
            "Raspberry Pi 4 Model B",
            "/etc/pi4.dtb, plat:",
            "2026-01-02T03:04:05Z",
        )
        .with("Model", "Raspberry Pi 4 Model B", "/etc/pi4.dtb")
        .with("Revision", "0xd03114", "plat:")
        .with("Serial number", serial, "plat:")
        .with("MAC address", "dc:a6:32:00:00:01", "plat:"),
    );
    inv.add_ci(
        Ci::new(
            "cpu:package0",
            "cpu",
            "Test CPU",
            "CPUID",
            "2026-01-02T03:04:05Z",
        )
        .with("Model", "Test CPU", "CPUID"),
    );
    inv.add_ci(
        Ci::new(
            "memory:main",
            "memory",
            "System memory",
            "/proc/meminfo",
            "2026-01-02T03:04:05Z",
        )
        .with("Usable memory", "4 GB", "/proc/meminfo")
        .missing("Memory modules", "not exposed"),
    );
    inv.add_ci(
        Ci::new(
            "firmware:platform",
            "firmware",
            "Platform firmware",
            "plat:",
            "2026-01-02T03:04:05Z",
        )
        .missing("Version", "not exposed"),
    );
    inv.add_ci(
        Ci::new(
            "pci:00:02.0",
            "pci_device",
            "00:02.0",
            "pci:",
            "2026-01-02T03:04:05Z",
        )
        .with("Vendor", "0x1af4", "pci:")
        .with("Device", "0x1041", "pci:")
        .with("Class", "Network controller (Ethernet) [0x020000]", "pci:"),
    );
    inv.add_ci(
        Ci::new(
            "driver:virtio-net",
            "driver",
            "virtio-net",
            "/etc/drivers.toml",
            "2026-01-02T03:04:05Z",
        )
        .with("Executable", "/usr/libexec/virtio-net", "/etc/drivers.toml")
        .with(
            "Match",
            "PCI vendor 0x1af4, device 0x1041",
            "/etc/drivers.toml",
        )
        .missing("Version", "driver table does not declare a version"),
    );
    inv.add_ci(
        Ci::new(
            "storage:block:0",
            "storage_device",
            "block:0",
            "block:",
            "2026-01-02T03:04:05Z",
        )
        .with("Capacity", "8 GB", "block:")
        .with("Mode", "Read-write", "block:")
        .with("Partitions", "1", "block:")
        .missing("Model", "storage backend does not expose device identity"),
    );
    inv.add_ci(
        Ci::new(
            "partition:block:0.1",
            "partition",
            "root",
            "block:",
            "2026-01-02T03:04:05Z",
        )
        .with("Device", "block:0", "block:")
        .with("Start LBA", "2048", "block:")
        .with("Sectors", "1000", "block:")
        .with("Capacity", "500 KB", "block:"),
    );
    inv.add_ci(
        Ci::new(
            "mount:/tmp",
            "mount",
            "/tmp",
            "/etc/mounts",
            "2026-01-02T03:04:05Z",
        )
        .with("Scheme", "ramfs:", "/etc/mounts"),
    );
    inv.add_ci(
        Ci::new(
            "net:eth0",
            "network_interface",
            "eth0",
            "net:",
            "2026-01-02T03:04:05Z",
        )
        .with("Type", "Ethernet/network", "net:")
        .with("MAC address", "02:00:00:00:00:01", "net:")
        .with("MTU", "1500 bytes", "net:")
        .with("State", "Up · link up", "net:"),
    );
    inv.add_ci(
        Ci::new(
            "service:ssh",
            "service",
            "ssh",
            "/etc/services.d",
            "2026-01-02T03:04:05Z",
        )
        .with("Enabled", "Enabled", "/etc/raven/services.enable")
        .with("Required", "Yes", "/etc/services.d")
        .with("Executable", "/usr/bin/sshd", "/etc/services.d"),
    );
    inv.relate("board:main", "contains", "pci:00:02.0", "test");
    inv.relate("driver:virtio-net", "binds_to", "pci:00:02.0", "test");
    inv.relate("storage:block:0", "contains", "partition:block:0.1", "test");
    inv.add_source("Packages", "unavailable", "RPX package authority is absent");
    inv.add_source("PCI", "available", "pci:: 1 device(s)");
    inv.finish()
}

fn find_node<'a>(nodes: &'a [ViewNode], id: &str) -> Option<&'a ViewNode> {
    for node in nodes {
        if node.id == id {
            return Some(node);
        }
        if let Some(found) = find_node(&node.children, id) {
            return Some(found);
        }
    }
    None
}

fn text(value: &Value) -> String {
    value.to_string()
}

#[test]
fn overview_shows_asset_identity_summary_and_sources() {
    let inventory = sample_inventory("10000000abcdef");
    let asset = AssetMetadata {
        asset_tag: "RAV-42".to_owned(),
        owner: "Operations".to_owned(),
        ..AssetMetadata::default()
    };
    let history = CmdbHistory {
        version: 1,
        baseline: Some(CmdbSnapshot {
            recorded_at: "2026-01-01T00:00:00Z".to_owned(),
            cis: Vec::new(),
            relationships: Vec::new(),
        }),
        entries: Vec::new(),
    };
    let pending = CmdbDiff::default();
    let view = overview(&inventory, &asset, &history, &pending).expect("overview");
    assert_eq!(view.title.as_deref(), Some("CMDB > Overview"));
    assert_eq!(
        find_node(&view.nodes, "overview_asset_0")
            .and_then(|node| node.value.as_ref())
            .map(text)
            .as_deref(),
        Some("\"RAV-42\"")
    );
    assert_eq!(
        find_node(&view.nodes, "overview_board_serial")
            .and_then(|node| node.value.as_ref())
            .map(text)
            .as_deref(),
        Some("\"10000000abcdef\"")
    );
    let summary = find_node(&view.nodes, "overview_ci_count")
        .and_then(|node| node.value.as_ref())
        .map(text)
        .expect("ci count");
    assert_eq!(summary, format!("\"{}\"", inventory.cis.len()));
    let sources = text(
        find_node(&view.nodes, "overview_sources")
            .and_then(|node| node.value.as_ref())
            .expect("sources"),
    );
    assert!(sources.contains("Packages"));
    assert!(sources.contains("Unavailable"));
}

#[test]
fn components_page_shows_devices_storage_network_and_unavailable_identity() {
    let inventory = sample_inventory("10000000abcdef");
    let view = components(&inventory).expect("components");
    assert_eq!(view.title.as_deref(), Some("CMDB > Components"));
    let devices = text(
        find_node(&view.nodes, "components_devices_table")
            .and_then(|node| node.value.as_ref())
            .expect("devices"),
    );
    assert!(devices.contains("00:02.0"));
    assert!(devices.contains("virtio-net"));
    assert!(devices.contains("0x1af4"));
    let storage_node = find_node(&view.nodes, "components_storage_table").expect("storage");
    let storage = text(storage_node.value.as_ref().expect("storage values"));
    assert!(storage.contains("identity data unavailable"));
    assert!(
        storage_node
            .help
            .as_deref()
            .is_some_and(|help| help.contains("serial number"))
    );
    let partitions = text(
        find_node(&view.nodes, "components_partitions_table")
            .and_then(|node| node.value.as_ref())
            .expect("partitions"),
    );
    assert!(partitions.contains("root"));
    let network = text(
        find_node(&view.nodes, "components_network_table")
            .and_then(|node| node.value.as_ref())
            .expect("network"),
    );
    assert!(network.contains("02:00:00:00:00:01"));
    let board = find_node(&view.nodes, "components_board_attr_2")
        .or_else(|| find_node(&view.nodes, "components_board_attr_1"));
    assert!(board.is_some());
}

#[test]
fn software_page_shows_os_drivers_services_and_package_gap() {
    let inventory = sample_inventory("10000000abcdef");
    let view = software(&inventory).expect("software");
    assert_eq!(view.title.as_deref(), Some("CMDB > Software"));
    let drivers_node = find_node(&view.nodes, "software_drivers_table").expect("drivers");
    let drivers = text(drivers_node.value.as_ref().expect("driver values"));
    assert!(drivers.contains("virtio-net"));
    assert!(drivers.contains("unavailable"));
    assert!(
        drivers_node
            .help
            .as_deref()
            .is_some_and(|help| help.contains("does not declare a version"))
    );
    let services = text(
        find_node(&view.nodes, "software_services_table")
            .and_then(|node| node.value.as_ref())
            .expect("services"),
    );
    assert!(services.contains("ssh"));
    let packages = find_node(&view.nodes, "software_packages_unavailable")
        .and_then(|node| node.help.as_deref())
        .expect("package gap");
    assert!(packages.contains("Package inventory unavailable"));
    assert!(packages.contains("RPX package authority is absent"));
}

#[test]
fn relationships_and_changes_pages_render_graph_and_diff() {
    let inventory = sample_inventory("new-serial");
    let relationships_view = relationships(&inventory).expect("relationships");
    let relationships_table = text(
        find_node(&relationships_view.nodes, "relationships_table")
            .and_then(|node| node.value.as_ref())
            .expect("relationships"),
    );
    assert!(relationships_table.contains("binds to"));
    assert!(relationships_table.contains("driver:virtio-net"));
    assert!(relationships_table.contains("partition:block:0.1"));

    let mut old_inventory = sample_inventory("old-serial");
    old_inventory.cis.retain(|ci| ci.id != "net:eth0");
    let previous = old_inventory.snapshot();
    let diff = CmdbDiff::between(Some(&previous), &inventory.snapshot());
    assert!(!diff.is_empty());
    let history = CmdbHistory {
        version: 1,
        baseline: Some(previous),
        entries: vec![CmdbHistoryEntry {
            recorded_at: "2026-01-01T00:00:00Z".to_owned(),
            changes: Vec::new(),
        }],
    };
    let view = changes(&history, &diff).expect("changes");
    let pending = text(
        find_node(&view.nodes, "changes_pending_table")
            .and_then(|node| node.value.as_ref())
            .expect("pending"),
    );
    assert!(pending.contains("Serial number"));
    assert!(pending.contains("new-serial"));
    assert!(pending.contains("net:eth0"));
    assert!(find_node(&view.nodes, "changes_record_snapshot").is_some());
    let history_table = text(
        find_node(&view.nodes, "changes_history_table")
            .and_then(|node| node.value.as_ref())
            .expect("history"),
    );
    assert!(history_table.contains("Baseline recorded"));
}

#[test]
fn asset_page_binds_editable_fields_and_uses_draft_values() {
    let saved = AssetMetadata {
        asset_tag: "saved".to_owned(),
        ..AssetMetadata::default()
    };
    let view = asset(
        &json!({"asset_tag": "draft-tag", "notes": "line 1\nline 2"}),
        &saved,
    )
    .expect("asset view");
    let tag = find_node(&view.nodes, "asset_asset_tag").expect("tag field");
    assert_eq!(tag.value, Some(json!("draft-tag")));
    assert_eq!(
        tag.extensions
            .get("x-setup-binding")
            .and_then(|binding| binding["capability"].as_str()),
        Some(CAP_ASSET)
    );
    let notes = find_node(&view.nodes, "asset_notes").expect("notes field");
    assert_eq!(notes.value, Some(json!("line 1\nline 2")));
    assert!(find_node(&view.nodes, "asset_apply").is_some());
}
