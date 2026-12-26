// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    LiveHardwareBackend, format_mac, format_pi_serial, parse_cpu_count, parse_meminfo,
    parse_os_release, parse_proc_net_dev, pci_class_label,
};
use crate::module::HardwareBackend;

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);
const PI5_DTB: &[u8] = include_bytes!("../../../../tests/fixtures/pi5/pi5-valid.dtb");
const SYSD_MANIFEST: &str = include_str!("../../../../etc/services.d/sysd.toml");

fn temp_root(tag: &str) -> PathBuf {
    let unique = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "raven-cmdb-collect-{tag}-{}-{unique}",
        std::process::id()
    ))
}

fn write(root: &Path, relative: &str, content: impl AsRef<[u8]>) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("dirs");
    }
    std::fs::write(path, content).expect("write fixture");
}

fn fixture_root() -> PathBuf {
    let root = temp_root("fixture");
    write(&root, "sys/hostname", "raven\n");
    write(
        &root,
        "sys/uname",
        "RavenBSD\nraven\n0.1\nRavenBSD 0.1 #1: test\nx86_64\n",
    );
    write(&root, "sys/version", "RavenBSD 0.1 #1: test\n");
    write(&root, "sys/kernel", "RavenBSD 0.1 test\n");
    write(
        &root,
        "etc/os-release",
        "NAME=RavenBSD\nVERSION_ID=\"0.1\"\nPRETTY_NAME=\"RavenBSD 0.1\"\nBUILD_ID=\"fixture\"\n",
    );
    write(
        &root,
        "etc/machine-id",
        "0123456789abcdef0123456789abcdef\n",
    );
    write(
        &root,
        "proc/meminfo",
        "MemTotal:       2097152 kB\nMemFree: 1024 kB\n",
    );
    write(
        &root,
        "proc/stat",
        "cpu 1 2 3 4\ncpu0 1 2 3 4\ncpu1 1 2 3 4\n",
    );
    write(
        &root,
        "proc/net/dev",
        "Inter-| Receive | Transmit\n face |bytes packets errs drop fifo frame compressed multicast|bytes packets errs drop fifo colls carrier compressed\n  eth0: 1 2 3 4 0 0 0 0 5 6 7 8 0 0 0 0\n    lo: 1 2 3 4 0 0 0 0 5 6 7 8 0 0 0 0\n",
    );
    write(&root, "etc/pi4.dtb", PI5_DTB);
    write(
        &root,
        "etc/drivers.toml",
        "[[driver]]\nname = \"virtio-net\"\nvendor = 0x1af4\ndevice = 0x1041\nexec = \"/usr/libexec/virtio-net\"\nargs = [\"bar=4\", \"serve\"]\ncycles = 1\n\n[[driver]]\nname = \"pl011\"\ncompatible = \"arm,pl011-axi\"\nexec = \"/usr/libexec/pl011\"\n",
    );
    write(&root, "sys/bus/pci/devices/0000:00:02.0/vendor", "0x1af4\n");
    write(&root, "sys/bus/pci/devices/0000:00:02.0/device", "0x1041\n");
    write(
        &root,
        "sys/bus/pci/devices/0000:00:02.0/class",
        "0x020000\n",
    );
    write(&root, "sys/bus/pci/devices/0000:00:02.0/revision", "0x01\n");
    write(&root, "sys/block/sda/size", "16384\n");
    write(&root, "sys/block/sda/ro", "0\n");
    write(&root, "sys/block/sda/sda1/size", "8192\n");
    write(&root, "etc/mounts", "/ initfs:\n/tmp ramfs:\n");
    write(&root, "etc/services.d/sysd.toml", SYSD_MANIFEST);
    write(&root, "etc/raven/services.enable", "sysd\n");
    root
}

#[test]
fn live_fixture_collects_cis_relationships_and_source_status() {
    let root = fixture_root();
    let inventory = LiveHardwareBackend::at(&root)
        .inventory()
        .expect("inventory");

    let system = inventory.ci("system:host").expect("system");
    assert_eq!(system.attr("Hostname"), Some("raven"));
    assert_eq!(system.attr("Architecture"), Some("x86_64"));
    assert_eq!(system.attr("Kernel"), Some("RavenBSD 0.1"));
    assert_eq!(
        system.attr("Machine ID"),
        Some("0123456789abcdef0123456789abcdef")
    );

    let os = inventory.ci("os:image").expect("os");
    assert_eq!(os.name, "RavenBSD 0.1");
    assert_eq!(os.attr("Version"), Some("0.1"));
    assert_eq!(os.attr("Build"), Some("fixture"));
    assert_eq!(os.attr("Kernel"), Some("RavenBSD 0.1"));

    let board = inventory.ci("board:main").expect("board");
    assert_eq!(board.name, "Raspberry Pi 5");
    assert_eq!(board.attr("Model"), Some("Raspberry Pi 5"));
    assert!(board.display_value("Serial number").contains("unavailable"));
    assert!(
        board
            .display_value("Serial number")
            .contains("platform board serial")
    );

    let cpu = inventory.ci("cpu:package0").expect("cpu");
    assert_eq!(cpu.attr("Logical CPUs"), Some("2"));
    assert!(
        cpu.display_value("Serial number")
            .contains("do not expose a serial number")
    );

    let memory = inventory.ci("memory:main").expect("memory");
    assert_eq!(memory.attr("Usable memory"), Some("2 GB"));
    assert_eq!(memory.attr("Installed memory"), Some("640 MB"));
    assert!(
        memory
            .display_value("Memory modules")
            .contains("not exposed")
    );

    let pci = inventory.ci("pci:0000:00:02.0").expect("pci");
    assert_eq!(pci.attr("Vendor"), Some("0x1af4"));
    assert_eq!(pci.attr("Device"), Some("0x1041"));
    assert!(
        pci.attr("Class")
            .expect("class")
            .contains("Network controller (Ethernet)")
    );
    assert_eq!(pci.attr("Revision"), Some("0x01"));

    let driver = inventory.ci("driver:virtio-net").expect("driver");
    assert!(
        driver
            .display_value("Version")
            .contains("does not declare a version")
    );
    assert!(inventory.relationships.iter().any(|rel| {
        rel.from == "driver:virtio-net" && rel.kind == "binds_to" && rel.to == "pci:0000:00:02.0"
    }));
    assert!(inventory.relationships.iter().any(|rel| {
        rel.from == "driver:pl011" && rel.kind == "binds_to" && rel.to.starts_with("dt:/soc")
    }));

    let storage = inventory.ci("storage:sda").expect("storage");
    assert_eq!(storage.attr("Capacity"), Some("8 MB"));
    assert_eq!(storage.attr("Mode"), Some("Read-write"));
    assert!(storage.display_value("Model").contains("unavailable"));
    let partition = inventory.ci("partition:sda.1").expect("partition");
    assert_eq!(partition.attr("Capacity"), Some("4 MB"));
    assert!(inventory.ci("mount:/tmp").is_some());

    let network = inventory.ci("net:eth0").expect("network");
    assert_eq!(network.attr("Type"), Some("Ethernet/network"));
    let lo = inventory.ci("net:lo").expect("loopback");
    assert_eq!(lo.attr("Type"), Some("Loopback"));

    let service = inventory.ci("service:sysd").expect("service");
    assert_eq!(service.attr("Enabled"), Some("Enabled"));
    assert_eq!(service.attr("Provides"), Some("scheme:sys"));

    let source = |name: &str| {
        inventory
            .sources
            .iter()
            .find(|source| source.source == name)
            .expect(name)
    };
    assert_eq!(source("DTB").status, "available");
    assert_eq!(source("PCI").status, "available");
    assert_eq!(source("Storage").status, "available");
    assert_eq!(source("Packages").status, "unavailable");
    assert!(
        source("Packages")
            .detail
            .contains("RPX package authority is absent")
    );
    assert_eq!(source("Network").status, "partial");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn live_backend_caches_inventory_until_fresh_or_invalidated() {
    let root = fixture_root();
    let backend = LiveHardwareBackend::at(&root);
    let first = backend.inventory().expect("first");
    assert_eq!(
        first.ci("system:host").and_then(|ci| ci.attr("Hostname")),
        Some("raven")
    );
    write(&root, "sys/hostname", "changed\n");
    let cached = backend.inventory().expect("cached");
    assert_eq!(
        cached.ci("system:host").and_then(|ci| ci.attr("Hostname")),
        Some("raven")
    );
    let fresh = backend.fresh_inventory().expect("fresh");
    assert_eq!(
        fresh.ci("system:host").and_then(|ci| ci.attr("Hostname")),
        Some("changed")
    );
    write(&root, "sys/hostname", "again\n");
    backend.invalidate_inventory();
    let after_invalidate = backend.inventory().expect("after invalidate");
    assert_eq!(
        after_invalidate
            .ci("system:host")
            .and_then(|ci| ci.attr("Hostname")),
        Some("again")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn live_backend_tolerates_missing_sources() {
    let root = temp_root("empty");
    std::fs::create_dir_all(&root).expect("root");
    let inventory = LiveHardwareBackend::at(&root)
        .inventory()
        .expect("inventory");
    let system = inventory.ci("system:host").expect("system");
    assert!(system.display_value("Hostname").contains("unavailable"));
    assert!(system.display_value("Kernel").contains("unavailable"));
    assert!(inventory.ci("board:main").is_some());
    assert!(inventory.ci("cpu:package0").is_some());
    assert!(inventory.ci("memory:main").is_some());
    assert!(
        inventory
            .sources
            .iter()
            .any(|source| source.source == "DTB" && source.status == "unavailable")
    );
    assert!(
        inventory
            .sources
            .iter()
            .any(|source| source.source == "Procfs" && source.status == "unavailable")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn parsing_helpers_decode_standard_formats() {
    assert_eq!(parse_meminfo("MemTotal: 1024 kB\n"), Some(1024 * 1024));
    assert_eq!(parse_meminfo("MemFree: 1 kB\n"), None);
    assert_eq!(parse_cpu_count("cpu 1 2\ncpu0 1 2\ncpu1 3 4\n"), Some(2));
    assert_eq!(parse_cpu_count("cpu 1 2\n"), None);
    assert_eq!(
        parse_proc_net_dev("h1\nh2\n eth0: 1 2\n lo: 3 4\n eth0: 5 6\n"),
        vec!["eth0".to_owned(), "lo".to_owned()]
    );
    let fields = parse_os_release("NAME=RavenBSD\nPRETTY_NAME=\"Raven \\\"BSD\\\"\"\n# comment\n");
    assert_eq!(fields.get("NAME").map(String::as_str), Some("RavenBSD"));
    assert_eq!(
        fields.get("PRETTY_NAME").map(String::as_str),
        Some("Raven \"BSD\"")
    );
    assert!(pci_class_label(0x0c, 0x03, 0x30).contains("USB xHCI"));
    assert!(pci_class_label(0x02, 0x00, 0x00).contains("Ethernet"));
    assert!(pci_class_label(0xff, 0, 0).contains("Unassigned"));
    assert_eq!(format_mac([0x02, 0, 0, 0, 0, 1]), "02:00:00:00:00:01");
    assert_eq!(format_pi_serial(0x1000_0000_abcd_ef01), "10000000abcdef01");
}
