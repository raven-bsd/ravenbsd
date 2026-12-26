// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Live host CMDB collectors for system, platform, PCI, storage, network, drivers and services.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use raven_fdt_lite::{Fdt, Node};

use raven_setup::control::format_timestamp;
use raven_setup::wire::ProtocolError;

use super::model::{Ci, CmdbInventory};
use super::module::HardwareBackend;
use super::store::CmdbStore;

const DTB_PATH: &str = "etc/pi4.dtb";
const DRIVERS_PATH: &str = "etc/drivers.toml";
const OS_RELEASE_PATHS: [&str; 2] = ["etc/os-release", "usr/lib/os-release"];
const MACHINE_ID_PATH: &str = "etc/machine-id";
const MOUNTS_PATH: &str = "etc/mounts";
#[cfg(target_os = "ravenbsd")]
const MAX_SCHEME_BYTES: usize = 1024 * 1024;
const INVENTORY_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
struct CachedInventory {
    inventory: CmdbInventory,
    fetched_at: Instant,
}

/// Live Hardware backend reading files, device trees and RavenBSD schemes.
#[derive(Clone, Debug)]
pub struct LiveHardwareBackend {
    root: PathBuf,
    store: CmdbStore,
    live_schemes: bool,
    cache: RefCell<Option<CachedInventory>>,
}

impl LiveHardwareBackend {
    /// Production backend rooted at `/`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
            store: CmdbStore::new(),
            live_schemes: cfg!(target_os = "ravenbsd"),
            cache: RefCell::new(None),
        }
    }

    /// Backend rooted at a fixture directory for tests.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            store: CmdbStore::at(root.clone()),
            root,
            live_schemes: false,
            cache: RefCell::new(None),
        }
    }

    /// Root directory used by this backend.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn collect_and_cache(&self) -> Result<CmdbInventory, ProtocolError> {
        let inventory = collect_inventory(&self.root, self.live_schemes)?;
        *self.cache.borrow_mut() = Some(CachedInventory {
            inventory: inventory.clone(),
            fetched_at: Instant::now(),
        });
        Ok(inventory)
    }
}

impl Default for LiveHardwareBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareBackend for LiveHardwareBackend {
    fn inventory(&self) -> Result<CmdbInventory, ProtocolError> {
        {
            let cache = self.cache.borrow();
            if let Some(cached) = cache.as_ref()
                && cached.fetched_at.elapsed() < INVENTORY_CACHE_TTL
            {
                return Ok(cached.inventory.clone());
            }
        }
        self.collect_and_cache()
    }

    fn fresh_inventory(&self) -> Result<CmdbInventory, ProtocolError> {
        self.collect_and_cache()
    }

    fn invalidate_inventory(&self) {
        self.cache.borrow_mut().take();
    }

    fn store(&self) -> &CmdbStore {
        &self.store
    }
}

/// Current UTC time as RFC 3339.
#[must_use]
pub(crate) fn now_rfc3339() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format_timestamp(seconds)
}

#[derive(Clone, Debug, Default)]
struct UnameFields {
    sysname: String,
    release: String,
    version: String,
    machine: String,
}

#[derive(Clone, Debug, Default)]
struct PlatFacts {
    model_id: Option<u32>,
    revision: Option<u32>,
    serial: Option<u64>,
    mac: Option<[u8; 6]>,
}

impl PlatFacts {
    fn is_empty(&self) -> bool {
        self.model_id.is_none()
            && self.revision.is_none()
            && self.serial.is_none()
            && self.mac.is_none()
    }
}

#[derive(Clone, Debug, Default)]
struct DtbFacts {
    model: Option<String>,
    compatibles: Vec<String>,
    memory_bytes: Option<u64>,
    cpu_models: Vec<String>,
    devices: Vec<DtbDevice>,
}

#[derive(Clone, Debug)]
struct DtbDevice {
    path: String,
    compatibles: Vec<String>,
}

#[derive(Clone, Debug)]
struct PciFact {
    name: String,
    vendor: u16,
    device: u16,
    class: u8,
    subclass: u8,
    prog_if: u8,
    revision: Option<u8>,
    interrupt_line: u8,
    interrupt_pin: u8,
    bars: Vec<u8>,
}

#[derive(Clone, Debug)]
struct PartitionFact {
    index: u32,
    name: String,
    start_lba: u64,
    sectors: u64,
}

#[derive(Clone, Debug)]
struct BlockFact {
    id: String,
    sectors: u64,
    sector_size: u32,
    read_only: bool,
    source: &'static str,
    partitions: Vec<PartitionFact>,
}

#[derive(Clone, Debug)]
struct MountFact {
    path: String,
    scheme: String,
}

#[derive(Clone, Debug)]
struct InterfaceFact {
    name: String,
    mac: Option<[u8; 6]>,
    mtu: Option<u16>,
    up: Option<bool>,
    link_up: Option<bool>,
    loopback: bool,
    ipv4: Option<[u8; 4]>,
    prefix: Option<u8>,
    source: &'static str,
}

#[derive(Clone, Debug)]
struct DriverFact {
    name: String,
    vendor: u16,
    device: u16,
    compatible: Option<String>,
    exec: String,
    args: Vec<String>,
}

#[derive(Clone, Debug)]
struct ServiceFact {
    name: String,
    description: String,
    exec: String,
    args: Vec<String>,
    needs: Vec<String>,
    provides: Vec<String>,
    enabled: bool,
    required: bool,
}

#[derive(Clone, Debug, Default)]
struct CpuIdentity {
    model: Option<String>,
    vendor: Option<String>,
    family_model_stepping: Option<String>,
    features: Vec<String>,
}

fn collect_inventory(root: &Path, live_schemes: bool) -> Result<CmdbInventory, ProtocolError> {
    let observed_at = now_rfc3339();
    let mut inv = CmdbInventory::new(observed_at.clone());

    let dtb = read_dtb_facts(root);
    match &dtb {
        Ok(facts) => inv.add_source(
            "DTB",
            "available",
            format!("{} ({} platform device(s))", DTB_PATH, facts.devices.len()),
        ),
        Err(error) => inv.add_source("DTB", "unavailable", error.clone()),
    }
    let dtb = dtb.unwrap_or_default();

    let plat = read_plat_facts(live_schemes);
    match &plat {
        Ok(facts) if !facts.is_empty() => inv.add_source(
            "plat:",
            "available",
            "board model, revision, serial and MAC".to_owned(),
        ),
        Ok(_) => inv.add_source(
            "plat:",
            "unavailable",
            "no board resources returned".to_owned(),
        ),
        Err(error) => inv.add_source("plat:", "unavailable", error.clone()),
    }
    let plat = plat.unwrap_or_default();

    let hostname = read_sys_text(root, live_schemes, "hostname")
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    let uname = read_sys_text(root, live_schemes, "uname")
        .ok()
        .map(|text| parse_uname(&text));
    let version = read_sys_text(root, live_schemes, "version").ok();
    let kernel_text = read_sys_text(root, live_schemes, "kernel").ok();
    if hostname.is_none() && uname.is_none() {
        inv.add_source(
            "sys:",
            "unavailable",
            read_sys_text(root, live_schemes, "hostname")
                .err()
                .unwrap_or_default(),
        );
    } else {
        inv.add_source(
            "sys:",
            "available",
            "hostname, uname, version and kernel".to_owned(),
        );
    }

    let (os_release, os_path) = read_os_release(root);
    if os_release.is_empty() {
        inv.add_source(
            "OS release",
            "unavailable",
            "no os-release file found".to_owned(),
        );
    } else {
        inv.add_source(
            "OS release",
            "available",
            os_path.unwrap_or_else(|| "/etc/os-release".to_owned()),
        );
    }
    let machine_id = std::fs::read_to_string(root.join(MACHINE_ID_PATH))
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());

    let memory_total = std::fs::read_to_string(root.join("proc/meminfo"))
        .ok()
        .and_then(|text| parse_meminfo(&text));
    let cpu_count = std::fs::read_to_string(root.join("proc/stat"))
        .ok()
        .and_then(|text| parse_cpu_count(&text));
    let proc_interfaces = std::fs::read_to_string(root.join("proc/net/dev"))
        .ok()
        .map(|text| parse_proc_net_dev(&text))
        .unwrap_or_default();
    let proc_available =
        memory_total.is_some() || cpu_count.is_some() || !proc_interfaces.is_empty();
    if proc_available {
        let mut parts = Vec::new();
        if memory_total.is_some() {
            parts.push("memory");
        }
        if cpu_count.is_some() {
            parts.push("CPUs");
        }
        if !proc_interfaces.is_empty() {
            parts.push("interfaces");
        }
        inv.add_source(
            "Procfs",
            if parts.len() == 3 {
                "available"
            } else {
                "partial"
            },
            parts.join(", "),
        );
    } else {
        inv.add_source(
            "Procfs",
            "unavailable",
            "/proc/meminfo, /proc/stat and /proc/net/dev are unavailable".to_owned(),
        );
    }

    let arch = uname
        .as_ref()
        .map(|fields| fields.machine.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| std::env::consts::ARCH.to_owned());

    // System CI.
    let mut system_ci = Ci::new(
        "system:host",
        "system",
        hostname
            .clone()
            .unwrap_or_else(|| "RavenBSD host".to_owned()),
        "sys:, /etc/machine-id, /proc",
        &observed_at,
    );
    if let Some(hostname) = &hostname {
        system_ci = system_ci.with("Hostname", hostname.clone(), "sys:");
    } else {
        system_ci = system_ci.missing("Hostname", "sys:hostname is unavailable");
    }
    system_ci = system_ci.with("Architecture", arch.clone(), "sys:uname");
    if let Some(machine_id) = &machine_id {
        system_ci = system_ci.with("Machine ID", machine_id.clone(), "/etc/machine-id");
    } else {
        system_ci = system_ci.missing("Machine ID", "/etc/machine-id is not present");
    }
    let kernel = kernel_label(uname.as_ref(), kernel_text.as_deref());
    if let Some(kernel) = &kernel {
        system_ci = system_ci.with("Kernel", kernel.clone(), "sys:");
    } else {
        system_ci = system_ci.missing("Kernel", "sys:kernel is unavailable");
    }
    let kernel_build = kernel_build_label(uname.as_ref(), version.as_deref());
    if let Some(build) = &kernel_build {
        system_ci = system_ci.with("Kernel build", build.clone(), "sys:");
    } else {
        system_ci = system_ci.missing("Kernel build", "sys:uname and sys:version are unavailable");
    }
    inv.add_ci(system_ci);

    // Operating system CI.
    let os_name = os_release_value(&os_release, &["PRETTY_NAME", "NAME", "ID"]);
    let os_version = os_release_value(&os_release, &["VERSION_ID", "VERSION"]);
    let os_build = os_release_value(&os_release, &["BUILD_ID"]);
    let mut os_ci = Ci::new(
        "os:image",
        "operating_system",
        os_name.clone().unwrap_or_else(|| "RavenBSD".to_owned()),
        "/etc/os-release",
        &observed_at,
    );
    if let Some(name) = &os_name {
        os_ci = os_ci.with("Name", name.clone(), "/etc/os-release");
    } else {
        os_ci = os_ci.missing("Name", "no PRETTY_NAME or NAME in os-release");
    }
    if let Some(version) = &os_version {
        os_ci = os_ci.with("Version", version.clone(), "/etc/os-release");
    } else {
        os_ci = os_ci.missing("Version", "no VERSION_ID or VERSION in os-release");
    }
    if let Some(build) = &os_build {
        os_ci = os_ci.with("Build", build.clone(), "/etc/os-release");
    }
    if let Some(kernel) = &kernel {
        os_ci = os_ci.with("Kernel", kernel.clone(), "sys:");
    }
    if let Some(build) = &kernel_build {
        os_ci = os_ci.with("Kernel build", build.clone(), "sys:");
    }
    os_ci = os_ci.with("Architecture", arch.clone(), "sys:uname");
    inv.add_ci(os_ci);
    inv.relate("system:host", "runs", "os:image", "sys:, /etc/os-release");

    // Board CI.
    let board_name = dtb.model.clone().unwrap_or_else(|| "Main board".to_owned());
    let mut board_ci = Ci::new(
        "board:main",
        "board",
        board_name,
        "/etc/pi4.dtb, plat:",
        &observed_at,
    );
    if let Some(model) = &dtb.model {
        board_ci = board_ci.with("Model", model.clone(), DTB_PATH);
    } else {
        board_ci = board_ci.missing("Model", "device tree model is unavailable");
    }
    if !dtb.compatibles.is_empty() {
        board_ci = board_ci.with("Compatible", dtb.compatibles.join(", "), DTB_PATH);
    } else {
        board_ci = board_ci.missing("Compatible", "device tree root compatible is unavailable");
    }
    board_ci = board_ci.with(
        "Platform",
        if dtb.model.is_some() || !dtb.compatibles.is_empty() {
            "Device tree platform"
        } else {
            "Generic host"
        },
        DTB_PATH,
    );
    match plat.model_id {
        Some(model) => board_ci = board_ci.with("Model ID", format!("0x{model:08x}"), "plat:"),
        None => board_ci = board_ci.missing("Model ID", "plat: model is unavailable"),
    }
    match plat.revision {
        Some(revision) => {
            board_ci = board_ci.with("Revision", format!("0x{revision:08x}"), "plat:");
        }
        None => board_ci = board_ci.missing("Revision", "plat: revision is unavailable"),
    }
    match plat.serial {
        Some(serial) => {
            board_ci = board_ci.with("Serial number", format_pi_serial(serial), "plat:");
        }
        None => {
            board_ci = board_ci.missing(
                "Serial number",
                if live_schemes {
                    "plat: serial is unavailable"
                } else {
                    "platform board serial is not available in this environment"
                },
            );
        }
    }
    match plat.mac {
        Some(mac) => {
            board_ci = board_ci.with("MAC address", format_mac(mac), "plat:");
        }
        None => board_ci = board_ci.missing("MAC address", "plat: mac is unavailable"),
    }
    inv.add_ci(board_ci);
    inv.relate(
        "system:host",
        "contains",
        "board:main",
        "sys:, /etc/pi4.dtb, plat:",
    );

    // Processor CI.
    let cpu_identity = cpu_identity(&dtb.cpu_models);
    let cpu_name = cpu_identity
        .model
        .clone()
        .unwrap_or_else(|| "Processor".to_owned());
    let cpu_source = if cfg!(target_arch = "x86_64") {
        "CPUID, /proc/stat"
    } else {
        "/proc/stat, /etc/pi4.dtb"
    };
    let mut cpu_ci = Ci::new("cpu:package0", "cpu", cpu_name, cpu_source, &observed_at);
    if let Some(model) = &cpu_identity.model {
        cpu_ci = cpu_ci.with("Model", model.clone(), cpu_source);
    } else {
        cpu_ci = cpu_ci.missing(
            "Model",
            "CPU model is not exposed by the current platform interface",
        );
    }
    cpu_ci = cpu_ci.with("Architecture", arch.clone(), "sys:uname");
    if let Some(count) = cpu_count {
        cpu_ci = cpu_ci.with("Logical CPUs", count.to_string(), "/proc/stat");
    } else {
        cpu_ci = cpu_ci.missing("Logical CPUs", "/proc/stat is unavailable");
    }
    if let Some(vendor) = &cpu_identity.vendor {
        cpu_ci = cpu_ci.with("Vendor", vendor.clone(), "CPUID");
    }
    if let Some(identity) = &cpu_identity.family_model_stepping {
        cpu_ci = cpu_ci.with("Family/Model/Stepping", identity.clone(), "CPUID");
    }
    if !cpu_identity.features.is_empty() {
        cpu_ci = cpu_ci.with("Features", cpu_identity.features.join(", "), "CPUID");
    }
    cpu_ci = cpu_ci.missing("Serial number", "CPU cores do not expose a serial number");
    inv.add_ci(cpu_ci);
    inv.relate("board:main", "contains", "cpu:package0", DTB_PATH);

    // Memory CI.
    let mut memory_ci = Ci::new(
        "memory:main",
        "memory",
        "System memory",
        "/proc/meminfo, /etc/pi4.dtb",
        &observed_at,
    );
    if let Some(bytes) = memory_total {
        memory_ci = memory_ci.with("Usable memory", format_bytes(bytes), "/proc/meminfo");
    } else {
        memory_ci = memory_ci.missing("Usable memory", "/proc/meminfo is unavailable");
    }
    if let Some(bytes) = dtb.memory_bytes {
        memory_ci = memory_ci.with("Installed memory", format_bytes(bytes), DTB_PATH);
    }
    memory_ci = memory_ci.missing(
        "Memory modules",
        "DIMM/SPD inventory is not exposed by the current platform interface",
    );
    inv.add_ci(memory_ci);
    inv.relate("board:main", "contains", "memory:main", DTB_PATH);

    // Platform firmware CI.
    let mut firmware_ci = Ci::new(
        "firmware:platform",
        "firmware",
        "Platform firmware",
        "plat:, /etc/pi4.dtb",
        &observed_at,
    );
    firmware_ci = firmware_ci.with("Type", "Platform firmware", "plat:");
    firmware_ci = firmware_ci.missing(
        "Version",
        "Platform firmware version is not exposed by the current platform interface",
    );
    inv.add_ci(firmware_ci);
    inv.relate("board:main", "contains", "firmware:platform", "plat:");
    inv.add_source(
        "Firmware",
        "unavailable",
        "platform firmware version is not exposed".to_owned(),
    );

    // Platform devices from the DTB.
    let mut platform_device_ids: Vec<(String, Vec<String>)> = Vec::new();
    for device in &dtb.devices {
        let name = device
            .compatibles
            .first()
            .cloned()
            .unwrap_or_else(|| device.path.clone());
        let id = format!("dt:{}", device.path);
        let mut ci = Ci::new(id.clone(), "platform_device", name, DTB_PATH, &observed_at);
        ci = ci.with("Path", device.path.clone(), DTB_PATH);
        ci = ci.with("Compatible", device.compatibles.join(", "), DTB_PATH);
        inv.add_ci(ci);
        inv.relate("board:main", "contains", id.clone(), DTB_PATH);
        platform_device_ids.push((id, device.compatibles.clone()));
    }

    // PCI devices.
    let pci_source = if live_schemes {
        "pci:"
    } else {
        "/sys/bus/pci/devices"
    };
    let pci_facts = match read_pci_devices(root, live_schemes) {
        Ok(devices) => {
            inv.add_source(
                "PCI",
                if devices.is_empty() {
                    "partial"
                } else {
                    "available"
                },
                if devices.is_empty() {
                    format!("{pci_source}: no devices reported")
                } else {
                    format!("{pci_source}: {} device(s)", devices.len())
                },
            );
            devices
        }
        Err(error) => {
            inv.add_source("PCI", "unavailable", error);
            Vec::new()
        }
    };
    let mut pci_device_ids: Vec<(String, u16, u16)> = Vec::new();
    for device in &pci_facts {
        let id = format!("pci:{}", device.name);
        let class = pci_class_label(device.class, device.subclass, device.prog_if);
        let mut ci = Ci::new(
            id.clone(),
            "pci_device",
            device.name.clone(),
            pci_source,
            &observed_at,
        );
        ci = ci.with("Vendor", format!("0x{:04x}", device.vendor), pci_source);
        ci = ci.with("Device", format!("0x{:04x}", device.device), pci_source);
        ci = ci.with("Class", class, pci_source);
        if let Some(revision) = device.revision {
            ci = ci.with("Revision", format!("0x{revision:02x}"), pci_source);
        }
        if device.interrupt_pin != 0 && device.interrupt_line != 0xff {
            ci = ci.with(
                "IRQ",
                format!(
                    "line {} · pin {}",
                    device.interrupt_line,
                    irq_pin_label(device.interrupt_pin)
                ),
                pci_source,
            );
        }
        if !device.bars.is_empty() {
            ci = ci.with(
                "BARs",
                device
                    .bars
                    .iter()
                    .map(|index| format!("BAR{index}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                pci_source,
            );
        }
        inv.add_ci(ci);
        inv.relate("board:main", "contains", id.clone(), pci_source);
        pci_device_ids.push((id, device.vendor, device.device));
    }

    // Drivers and bindings.
    let drivers = match read_drivers(root) {
        Ok(drivers) => {
            inv.add_source(
                "Drivers",
                "available",
                format!("{DRIVERS_PATH}: {} configured", drivers.len()),
            );
            drivers
        }
        Err(error) => {
            inv.add_source("Drivers", "unavailable", error);
            Vec::new()
        }
    };
    for driver in &drivers {
        let id = format!("driver:{}", driver.name);
        let match_text = if let Some(compatible) = &driver.compatible {
            format!("compatible {compatible}")
        } else {
            format!(
                "PCI vendor 0x{:04x}, device 0x{:04x}",
                driver.vendor, driver.device
            )
        };
        let mut ci = Ci::new(
            id.clone(),
            "driver",
            driver.name.clone(),
            DRIVERS_PATH,
            &observed_at,
        );
        ci = ci.with("Executable", driver.exec.clone(), DRIVERS_PATH);
        if !driver.args.is_empty() {
            ci = ci.with("Arguments", driver.args.join(" "), DRIVERS_PATH);
        }
        ci = ci.with("Match", match_text, DRIVERS_PATH);
        ci = ci.missing("Version", "driver table does not declare a version");
        inv.add_ci(ci);
        if driver.vendor != 0 || driver.device != 0 {
            for (device_id, vendor, device) in &pci_device_ids {
                if *vendor == driver.vendor && *device == driver.device {
                    inv.relate(id.clone(), "binds_to", device_id.clone(), DRIVERS_PATH);
                }
            }
        }
        if let Some(compatible) = &driver.compatible {
            for (device_id, compatibles) in &platform_device_ids {
                if compatibles.iter().any(|entry| entry == compatible) {
                    inv.relate(id.clone(), "binds_to", device_id.clone(), DRIVERS_PATH);
                }
            }
        }
    }

    // Storage devices and partitions.
    let block_source = if live_schemes { "block:" } else { "/sys/block" };
    let blocks = match read_block_devices(root, live_schemes) {
        Ok(devices) => {
            inv.add_source(
                "Storage",
                if devices.is_empty() {
                    "partial"
                } else {
                    "available"
                },
                if devices.is_empty() {
                    format!("{block_source}: no block devices reported")
                } else {
                    format!("{block_source}: {} block device(s)", devices.len())
                },
            );
            devices
        }
        Err(error) => {
            inv.add_source("Storage", "unavailable", error);
            Vec::new()
        }
    };
    for block in &blocks {
        let id = format!("storage:{}", block.id);
        let bytes = u64::from(block.sector_size).saturating_mul(block.sectors);
        let mut ci = Ci::new(
            id.clone(),
            "storage_device",
            block.id.clone(),
            block.source,
            &observed_at,
        );
        ci = ci.with("Capacity", format_bytes(bytes), block.source);
        ci = ci.with("Sectors", block.sectors.to_string(), block.source);
        ci = ci.with(
            "Sector size",
            format!("{} bytes", block.sector_size),
            block.source,
        );
        ci = ci.with(
            "Mode",
            if block.read_only {
                "Read-only"
            } else {
                "Read-write"
            },
            block.source,
        );
        ci = ci.with(
            "Partitions",
            block.partitions.len().to_string(),
            block.source,
        );
        let identity_reason = "storage backend does not expose device identity";
        ci = ci
            .missing("Model", identity_reason)
            .missing("Serial number", identity_reason)
            .missing("Firmware version", identity_reason);
        inv.add_ci(ci);
        inv.relate("board:main", "contains", id.clone(), block.source);
        for partition in &block.partitions {
            let partition_id = format!("partition:{}.{}", block.id, partition.index);
            let name = if partition.name.is_empty() {
                format!("Partition {}", partition.index)
            } else {
                partition.name.clone()
            };
            let mut part_ci = Ci::new(
                partition_id.clone(),
                "partition",
                name,
                block.source,
                &observed_at,
            );
            part_ci = part_ci.with("Device", block.id.clone(), block.source);
            part_ci = part_ci.with("Index", partition.index.to_string(), block.source);
            part_ci = part_ci.with("Start LBA", partition.start_lba.to_string(), block.source);
            part_ci = part_ci.with("Sectors", partition.sectors.to_string(), block.source);
            part_ci = part_ci.with(
                "Capacity",
                format_bytes(u64::from(block.sector_size).saturating_mul(partition.sectors)),
                block.source,
            );
            inv.add_ci(part_ci);
            inv.relate(id.clone(), "contains", partition_id, block.source);
        }
    }

    // Persistent mount table.
    match read_mounts(root) {
        Ok(mounts) => {
            inv.add_source(
                "Mounts",
                "available",
                format!("{MOUNTS_PATH}: {} entry/entries", mounts.len()),
            );
            for mount in mounts {
                let id = format!("mount:{}", mount.path);
                let ci = Ci::new(
                    id.clone(),
                    "mount",
                    mount.path.clone(),
                    MOUNTS_PATH,
                    &observed_at,
                )
                .with("Path", mount.path.clone(), MOUNTS_PATH)
                .with("Scheme", mount.scheme.clone(), MOUNTS_PATH);
                inv.add_ci(ci);
                inv.relate("system:host", "has_mount", id, MOUNTS_PATH);
            }
        }
        Err(error) => inv.add_source("Mounts", "unavailable", error),
    }

    // Network interfaces.
    let (interfaces, network_source) = read_interfaces(live_schemes, &proc_interfaces);
    inv.add_source("Network", network_source.0, network_source.1);
    for interface in &interfaces {
        let id = format!("net:{}", interface.name);
        let kind = if interface.loopback || interface.name == "lo" {
            "Loopback"
        } else {
            "Ethernet/network"
        };
        let mut ci = Ci::new(
            id.clone(),
            "network_interface",
            interface.name.clone(),
            interface.source,
            &observed_at,
        );
        ci = ci.with("Type", kind, interface.source);
        if let Some(mac) = interface.mac {
            ci = ci.with("MAC address", format_mac(mac), interface.source);
        }
        if let Some(mtu) = interface.mtu {
            ci = ci.with("MTU", format!("{mtu} bytes"), interface.source);
        }
        if let (Some(up), Some(link_up)) = (interface.up, interface.link_up) {
            let state = match (up, link_up) {
                (true, true) => "Up · link up",
                (true, false) => "Up · no link",
                (false, _) => "Down",
            };
            ci = ci.with("State", state, interface.source);
        }
        if let Some(address) = interface.ipv4 {
            let prefix = interface.prefix.unwrap_or(0);
            ci = ci.with(
                "IPv4 address",
                format!(
                    "{}.{}.{}.{}/{prefix}",
                    address[0], address[1], address[2], address[3]
                ),
                interface.source,
            );
        }
        ci = ci.missing(
            "Hardware binding",
            "network service does not expose interface-to-device binding",
        );
        inv.add_ci(ci);
        inv.relate("system:host", "has_interface", id, interface.source);
    }

    // Services.
    match read_services(root) {
        Ok(services) => {
            inv.add_source(
                "Services",
                "available",
                format!("{} configured service(s)", services.len()),
            );
            let service_names: Vec<String> = services
                .iter()
                .map(|service| service.name.clone())
                .collect();
            for service in &services {
                let id = format!("service:{}", service.name);
                let mut ci = Ci::new(
                    id.clone(),
                    "service",
                    service.name.clone(),
                    "/etc/services.d",
                    &observed_at,
                );
                if !service.description.trim().is_empty() {
                    ci = ci.with(
                        "Description",
                        service.description.clone(),
                        "/etc/services.d",
                    );
                }
                ci = ci.with("Executable", service.exec.clone(), "/etc/services.d");
                if !service.args.is_empty() {
                    ci = ci.with("Arguments", service.args.join(" "), "/etc/services.d");
                }
                ci = ci.with(
                    "Enabled",
                    if service.enabled {
                        "Enabled"
                    } else {
                        "Disabled"
                    },
                    "/etc/raven/services.enable",
                );
                ci = ci.with(
                    "Required",
                    if service.required { "Yes" } else { "No" },
                    "/etc/services.d",
                );
                if !service.provides.is_empty() {
                    ci = ci.with("Provides", service.provides.join(", "), "/etc/services.d");
                }
                if !service.needs.is_empty() {
                    ci = ci.with("Needs", service.needs.join(", "), "/etc/services.d");
                }
                inv.add_ci(ci);
                inv.relate("system:host", "runs", id, "/etc/services.d");
                for needed in &service.needs {
                    if service_names.iter().any(|name| name == needed) {
                        inv.relate(
                            format!("service:{}", service.name),
                            "depends_on",
                            format!("service:{needed}"),
                            "/etc/services.d",
                        );
                    }
                }
            }
        }
        Err(error) => inv.add_source("Services", "unavailable", error),
    }

    let (package_status, package_detail) = package_status(root);
    inv.add_source("Packages", package_status, package_detail);

    Ok(inv.finish())
}

fn read_sys_text(root: &Path, live_schemes: bool, name: &str) -> Result<String, String> {
    if live_schemes {
        return read_sys_scheme(name);
    }
    let fixture = root.join("sys").join(name);
    if let Ok(text) = std::fs::read_to_string(&fixture) {
        return Ok(text);
    }
    if root == Path::new("/") {
        return host_sys_fallback(name);
    }
    Err(format!("sys:{name} is unavailable"))
}

#[cfg(target_os = "ravenbsd")]
fn read_sys_scheme(name: &str) -> Result<String, String> {
    let path = format!("sys:{name}");
    let bytes = read_scheme_bytes(&path)?;
    String::from_utf8(bytes).map_err(|_| format!("{path}: response is not UTF-8"))
}

#[cfg(not(target_os = "ravenbsd"))]
fn read_sys_scheme(_name: &str) -> Result<String, String> {
    Err("sys: scheme is only available on RavenBSD".to_owned())
}

#[cfg(not(target_os = "ravenbsd"))]
fn host_sys_fallback(name: &str) -> Result<String, String> {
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
        "version" => Ok(format!("{} development-host\n", std::env::consts::OS)),
        "kernel" => Ok(format!(
            "RavenBSD {} development-host\n",
            std::env::consts::OS
        )),
        "uptime" => Ok("0\n".to_owned()),
        other => Err(format!("sys:{other} is unavailable")),
    }
}

#[cfg(target_os = "ravenbsd")]
fn host_sys_fallback(_name: &str) -> Result<String, String> {
    Err("sys: scheme fallback is unavailable".to_owned())
}

#[cfg(target_os = "ravenbsd")]
fn read_scheme_bytes(path: &str) -> Result<Vec<u8>, String> {
    use raven_proto_fs::WIRE_OPEN_READ;
    use raven_scheme::Client;

    let client = Client::new();
    let handle = client
        .open(path, u32::from(WIRE_OPEN_READ))
        .map_err(|error| format!("{path}: {}", error.description()))?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let read = client
            .read(handle, 0, &mut buffer)
            .map_err(|error| format!("{path}: {}", error.description()))?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(buffer.get(..read).unwrap_or_default());
        if data.len() > MAX_SCHEME_BYTES {
            let _ = client.close(handle);
            return Err(format!("{path}: response exceeds {MAX_SCHEME_BYTES} bytes"));
        }
    }
    let _ = client.close(handle);
    Ok(data)
}

#[cfg(target_os = "ravenbsd")]
fn read_scheme_once(path: &str, length: usize) -> Result<Vec<u8>, String> {
    use raven_proto_fs::WIRE_OPEN_READ;
    use raven_scheme::Client;

    let client = Client::new();
    let handle = client
        .open(path, u32::from(WIRE_OPEN_READ))
        .map_err(|error| format!("{path}: {}", error.description()))?;
    let mut buffer = vec![0u8; length.max(1)];
    let result = client
        .read(handle, 0, &mut buffer)
        .map_err(|error| format!("{path}: {}", error.description()));
    let _ = client.close(handle);
    let read = result?;
    buffer.truncate(read);
    Ok(buffer)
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

fn kernel_label(uname: Option<&UnameFields>, fallback: Option<&str>) -> Option<String> {
    if let Some(uname) = uname {
        let sysname = uname.sysname.trim();
        let release = uname.release.trim();
        if !sysname.is_empty() && !release.is_empty() {
            return Some(format!("{sysname} {release}"));
        }
        if !sysname.is_empty() {
            return Some(sysname.to_owned());
        }
        if !release.is_empty() {
            return Some(release.to_owned());
        }
    }
    fallback
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn kernel_build_label(uname: Option<&UnameFields>, fallback: Option<&str>) -> Option<String> {
    if let Some(uname) = uname {
        let version = uname.version.trim();
        if !version.is_empty() {
            return Some(version.to_owned());
        }
    }
    fallback
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn os_release_value(fields: &BTreeMap<String, String>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = fields.get(*key)
            && !value.trim().is_empty()
        {
            return Some(value.clone());
        }
    }
    None
}

fn read_os_release(root: &Path) -> (BTreeMap<String, String>, Option<String>) {
    for relative in OS_RELEASE_PATHS {
        let path = root.join(relative);
        if let Ok(text) = std::fs::read_to_string(&path) {
            return (parse_os_release(&text), Some(format!("/{relative}")));
        }
    }
    (BTreeMap::new(), None)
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

fn unquote_os_release(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('"') {
        let inner = rest.strip_suffix('"').unwrap_or(rest);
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
    } else if let Some(rest) = raw.strip_prefix('\'') {
        rest.strip_suffix('\'').unwrap_or(rest).to_owned()
    } else {
        raw.to_owned()
    }
}

fn parse_meminfo(text: &str) -> Option<u64> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some("MemTotal:") {
            let kilobytes = parts.next()?.parse::<u64>().ok()?;
            return kilobytes.checked_mul(1024);
        }
    }
    None
}

fn parse_cpu_count(text: &str) -> Option<u32> {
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

fn parse_proc_net_dev(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in text.lines().skip(2) {
        if let Some((name, _)) = line.split_once(':') {
            let name = name.trim();
            if !name.is_empty() && !names.iter().any(|existing: &String| existing == name) {
                names.push(name.to_owned());
            }
        }
    }
    names
}

fn read_dtb_facts(root: &Path) -> Result<DtbFacts, String> {
    let path = root.join(DTB_PATH);
    let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    parse_dtb(&bytes).map_err(|error| format!("{}: {error}", path.display()))
}

fn parse_dtb(bytes: &[u8]) -> Result<DtbFacts, String> {
    let fdt = Fdt::parse(bytes).map_err(|error| error.to_string())?;
    let root = fdt
        .root()
        .ok_or_else(|| "device tree root node is missing".to_owned())?;
    let mut facts = DtbFacts {
        model: root.property_str("model").map(str::to_owned),
        compatibles: decode_strlist(root.property("compatible")),
        ..DtbFacts::default()
    };
    let root_address_cells = root.address_cells();
    let root_size_cells = root.size_cells();
    for child in root.children() {
        if (child.property_str("device_type") == Some("memory")
            || child.name().starts_with("memory"))
            && let Ok(regs) = child.reg_checked(root_address_cells, root_size_cells)
        {
            let mut total = 0u64;
            for (_, size) in regs {
                total = total.saturating_add(size);
            }
            if total > 0 {
                facts.memory_bytes = Some(facts.memory_bytes.unwrap_or(0).saturating_add(total));
            }
        }
        if child.name() == "cpus" || child.property_str("device_type") == Some("cpus") {
            for cpu in child.children() {
                if cpu.property_str("device_type") == Some("cpu")
                    || cpu.name() == "cpu"
                    || cpu.name().starts_with("cpu@")
                {
                    if let Some(compatible) = cpu.property_str("compatible") {
                        if !facts.cpu_models.iter().any(|model| model == compatible) {
                            facts.cpu_models.push(compatible.to_owned());
                        }
                    } else if let Some(model) = cpu.property_str("model")
                        && !facts.cpu_models.iter().any(|entry| entry == model)
                    {
                        facts.cpu_models.push(model.to_owned());
                    }
                }
            }
        }
    }
    collect_platform_devices(root, "", 0, &mut facts.devices);
    Ok(facts)
}

fn collect_platform_devices(node: Node<'_>, path: &str, depth: usize, out: &mut Vec<DtbDevice>) {
    if depth > 24 {
        return;
    }
    if matches!(
        node.property_str("status"),
        Some("disabled" | "fail" | "fail-sss")
    ) {
        return;
    }
    let name = node.name();
    let current = if name.is_empty() {
        path.to_owned()
    } else {
        format!("{path}/{name}")
    };
    if depth > 0
        && node.property("compatible").is_some()
        && node.property("reg").is_some()
        && mmio_child(&node)
    {
        let compatibles = decode_strlist(node.property("compatible"));
        if !compatibles.is_empty() {
            out.push(DtbDevice {
                path: current.clone(),
                compatibles,
            });
        }
    }
    for child in node.children() {
        collect_platform_devices(child, &current, depth.saturating_add(1), out);
    }
}

fn mmio_child(node: &Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return true;
    };
    parent.parent().is_none() || parent.property("ranges").is_some()
}

fn decode_strlist(value: Option<&[u8]>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    value
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect()
}

fn read_plat_facts(live_schemes: bool) -> Result<PlatFacts, String> {
    if !live_schemes {
        return Err("plat: scheme is only queried on the live target".to_owned());
    }
    read_plat_scheme()
}

#[cfg(target_os = "ravenbsd")]
fn read_plat_scheme() -> Result<PlatFacts, String> {
    let mut errors = Vec::new();
    let mut facts = PlatFacts::default();
    match read_scheme_once("plat:model", 4) {
        Ok(bytes) => {
            facts.model_id = bytes.get(..4).map(|bytes| {
                let mut array = [0u8; 4];
                array.copy_from_slice(bytes);
                u32::from_le_bytes(array)
            })
        }
        Err(error) => errors.push(error),
    }
    match read_scheme_once("plat:revision", 4) {
        Ok(bytes) => {
            facts.revision = bytes.get(..4).map(|bytes| {
                let mut array = [0u8; 4];
                array.copy_from_slice(bytes);
                u32::from_le_bytes(array)
            })
        }
        Err(error) => errors.push(error),
    }
    match read_scheme_once("plat:serial", 8) {
        Ok(bytes) => {
            facts.serial = bytes.get(..8).map(|bytes| {
                let mut array = [0u8; 8];
                array.copy_from_slice(bytes);
                u64::from_le_bytes(array)
            })
        }
        Err(error) => errors.push(error),
    }
    match read_scheme_once("plat:mac", 6) {
        Ok(bytes) => {
            facts.mac = bytes.get(..6).map(|bytes| {
                let mut array = [0u8; 6];
                array.copy_from_slice(bytes);
                array
            })
        }
        Err(error) => errors.push(error),
    }
    if facts.is_empty() {
        Err(if errors.is_empty() {
            "no platform board resources returned".to_owned()
        } else {
            errors.join("; ")
        })
    } else {
        Ok(facts)
    }
}

#[cfg(not(target_os = "ravenbsd"))]
fn read_plat_scheme() -> Result<PlatFacts, String> {
    Err("plat: scheme is only available on RavenBSD".to_owned())
}

#[cfg(target_arch = "x86_64")]
fn cpu_identity(dtb_cpus: &[String]) -> CpuIdentity {
    use core::arch::x86_64::__cpuid;

    let leaf0 = __cpuid(0);
    let mut vendor = Vec::with_capacity(12);
    vendor.extend_from_slice(&leaf0.ebx.to_le_bytes());
    vendor.extend_from_slice(&leaf0.edx.to_le_bytes());
    vendor.extend_from_slice(&leaf0.ecx.to_le_bytes());
    let vendor = String::from_utf8_lossy(&vendor).trim().to_owned();
    let leaf1 = __cpuid(1);
    let base_family = (leaf1.eax >> 8) & 0xf;
    let ext_family = (leaf1.eax >> 20) & 0xff;
    let family = if base_family == 0xf {
        base_family + ext_family
    } else {
        base_family
    };
    let base_model = (leaf1.eax >> 4) & 0xf;
    let ext_model = (leaf1.eax >> 16) & 0xf;
    let model_number = if base_family == 6 || base_family == 15 {
        (ext_model << 4) | base_model
    } else {
        base_model
    };
    let stepping = leaf1.eax & 0xf;
    let mut model = None;
    if leaf0.eax >= 0x8000_0004 {
        let mut brand = Vec::with_capacity(48);
        for leaf in [0x8000_0002_u32, 0x8000_0003, 0x8000_0004] {
            let info = __cpuid(leaf);
            brand.extend_from_slice(&info.eax.to_le_bytes());
            brand.extend_from_slice(&info.ebx.to_le_bytes());
            brand.extend_from_slice(&info.ecx.to_le_bytes());
            brand.extend_from_slice(&info.edx.to_le_bytes());
        }
        let brand = String::from_utf8_lossy(&brand)
            .trim_matches(|character: char| character == '\0' || character.is_whitespace())
            .to_owned();
        if !brand.is_empty() {
            model = Some(brand);
        }
    }
    if model.is_none() && !dtb_cpus.is_empty() {
        model = Some(dtb_cpus.join(", "));
    }
    let mut features: Vec<String> = Vec::new();
    if leaf1.edx & (1 << 26) != 0 {
        features.push("SSE2".to_owned());
    }
    if leaf1.ecx & (1 << 20) != 0 {
        features.push("SSE4.2".to_owned());
    }
    if leaf1.ecx & (1 << 25) != 0 {
        features.push("AES-NI".to_owned());
    }
    if leaf1.ecx & (1 << 28) != 0 {
        features.push("AVX".to_owned());
    }
    if leaf1.ecx & (1 << 30) != 0 {
        features.push("RDRAND".to_owned());
    }
    CpuIdentity {
        model,
        vendor: (!vendor.is_empty()).then_some(vendor),
        family_model_stepping: Some(format!("{family}/{model_number}/{stepping}")),
        features,
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn cpu_identity(dtb_cpus: &[String]) -> CpuIdentity {
    CpuIdentity {
        model: (!dtb_cpus.is_empty()).then(|| dtb_cpus.join(", ")),
        ..CpuIdentity::default()
    }
}

fn read_pci_devices(root: &Path, live_schemes: bool) -> Result<Vec<PciFact>, String> {
    if live_schemes {
        read_pci_scheme()
    } else {
        read_pci_fixture(root)
    }
}

#[cfg(target_os = "ravenbsd")]
fn read_pci_scheme() -> Result<Vec<PciFact>, String> {
    use raven_proto_dev::{DEVICE_INFO_LEN, DeviceInfo};
    use raven_proto_fs::{DirEntryIter, WIRE_OPEN_READ};
    use raven_scheme::Client;

    let client = Client::new();
    let root = client
        .open("pci:", u32::from(WIRE_OPEN_READ))
        .map_err(|error| format!("pci:: {}", error.description()))?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = client
            .read(root, 0, &mut buffer)
            .map_err(|error| format!("pci:: {}", error.description()))?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(buffer.get(..read).unwrap_or_default());
        if data.len() > MAX_SCHEME_BYTES {
            let _ = client.close(root);
            return Err("pci: directory response is too large".to_owned());
        }
    }
    let _ = client.close(root);
    let mut devices = Vec::new();
    for entry in DirEntryIter::new(&data) {
        let entry = entry.map_err(|error| format!("pci: directory entry: {error}"))?;
        let name = String::from_utf8(entry.name.to_vec())
            .map_err(|_| "pci: device name is not UTF-8".to_owned())?;
        if name.is_empty() {
            continue;
        }
        let path = format!("pci:/{name}/info");
        let bytes = read_scheme_bytes(&path)?;
        let info = DeviceInfo::decode(bytes.get(..DEVICE_INFO_LEN).unwrap_or(&bytes))
            .ok_or_else(|| format!("{path}: invalid device record"))?;
        let mut bars = Vec::new();
        for (index, value) in info.bars.iter().enumerate() {
            if *value != 0 {
                bars.push(index as u8);
            }
        }
        devices.push(PciFact {
            name: info.name(),
            vendor: info.vendor,
            device: info.device,
            class: info.class,
            subclass: info.subclass,
            prog_if: info.prog_if,
            revision: Some(info.revision),
            interrupt_line: info.interrupt_line,
            interrupt_pin: info.interrupt_pin,
            bars,
        });
    }
    Ok(devices)
}

#[cfg(not(target_os = "ravenbsd"))]
fn read_pci_scheme() -> Result<Vec<PciFact>, String> {
    Err("pci: scheme is only available on RavenBSD".to_owned())
}

fn read_pci_fixture(root: &Path) -> Result<Vec<PciFact>, String> {
    let pci_root = root.join("sys/bus/pci/devices");
    let entries =
        std::fs::read_dir(&pci_root).map_err(|error| format!("{}: {error}", pci_root.display()))?;
    let mut devices = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("{}: {error}", pci_root.display()))?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let read_trim = |file: &str| {
            std::fs::read_to_string(path.join(file))
                .ok()
                .map(|text| text.trim().to_owned())
        };
        let vendor = read_trim("vendor")
            .and_then(|text| parse_hex_u32(&text))
            .and_then(|value| u16::try_from(value).ok())
            .ok_or_else(|| format!("{}: missing or invalid vendor id", path.display()))?;
        let device = read_trim("device")
            .and_then(|text| parse_hex_u32(&text))
            .and_then(|value| u16::try_from(value).ok())
            .ok_or_else(|| format!("{}: missing or invalid device id", path.display()))?;
        let class_value = read_trim("class")
            .and_then(|text| parse_hex_u32(&text))
            .unwrap_or(0);
        let revision = read_trim("revision")
            .and_then(|text| parse_hex_u32(&text))
            .and_then(|value| u8::try_from(value).ok());
        let interrupt_line = read_trim("irq_line")
            .and_then(|text| text.parse::<u8>().ok())
            .unwrap_or(0xff);
        let interrupt_pin = read_trim("irq_pin")
            .and_then(|text| text.parse::<u8>().ok())
            .unwrap_or(0);
        devices.push(PciFact {
            name,
            vendor,
            device,
            class: ((class_value >> 16) & 0xff) as u8,
            subclass: ((class_value >> 8) & 0xff) as u8,
            prog_if: (class_value & 0xff) as u8,
            revision,
            interrupt_line,
            interrupt_pin,
            bars: Vec::new(),
        });
    }
    devices.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(devices)
}

fn parse_hex_u32(text: &str) -> Option<u32> {
    let value = text.trim();
    let value = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    u32::from_str_radix(value, 16).ok()
}

fn pci_class_label(class: u8, subclass: u8, prog_if: u8) -> String {
    let base = match class {
        0x01 => "Mass storage controller",
        0x02 => "Network controller",
        0x03 => "Display controller",
        0x04 => "Multimedia controller",
        0x05 => "Memory controller",
        0x06 => "Bridge",
        0x07 => "Communication controller",
        0x08 => "System peripheral",
        0x09 => "Input device controller",
        0x0a => "Docking station",
        0x0b => "Processor",
        0x0c => "Serial bus controller",
        0x0d => "Wireless controller",
        0x0e => "Intelligent I/O controller",
        0x0f => "Satellite controller",
        0x10 => "Encryption controller",
        0x11 => "Signal processing controller",
        0x12 => "Processing accelerator",
        0x13 => "Non-essential instrumentation",
        0x40 => "Coprocessor",
        0xff => "Unassigned class",
        _ => "Unknown class",
    };
    let detail = match (class, subclass) {
        (0x01, 0x00) => "SCSI",
        (0x01, 0x01) => "IDE",
        (0x01, 0x06) => "SATA/AHCI",
        (0x01, 0x08) => "NVMe",
        (0x02, 0x00) => "Ethernet",
        (0x02, 0x80) => "Other network",
        (0x06, 0x00) => "Host bridge",
        (0x06, 0x04) => "PCI bridge",
        (0x0c, 0x03) => match prog_if {
            0x00 => "USB UHCI",
            0x10 => "USB OHCI",
            0x20 => "USB EHCI",
            0x30 => "USB xHCI",
            _ => "USB controller",
        },
        (0x0c, 0x00) => "FireWire",
        (0x0c, 0x05) => "SMBus",
        _ => "",
    };
    let label = if detail.is_empty() {
        base.to_owned()
    } else {
        format!("{base} ({detail})")
    };
    format!("{label} [0x{class:02x}{subclass:02x}{prog_if:02x}]")
}

fn irq_pin_label(pin: u8) -> &'static str {
    match pin {
        1 => "A",
        2 => "B",
        3 => "C",
        4 => "D",
        _ => "?",
    }
}

fn read_drivers(root: &Path) -> Result<Vec<DriverFact>, String> {
    let path = root.join(DRIVERS_PATH);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let drivers = raven_proto_dev::parse_drivers(&text)
        .map_err(|_| format!("{}: invalid driver table", path.display()))?;
    Ok(drivers
        .into_iter()
        .map(|driver| DriverFact {
            name: driver.name,
            vendor: driver.vendor,
            device: driver.device,
            compatible: driver.compatible,
            exec: driver.exec,
            args: driver.args,
        })
        .collect())
}

fn read_block_devices(root: &Path, live_schemes: bool) -> Result<Vec<BlockFact>, String> {
    if live_schemes {
        read_block_scheme()
    } else {
        read_block_fixture(root)
    }
}

#[cfg(target_os = "ravenbsd")]
fn read_block_scheme() -> Result<Vec<BlockFact>, String> {
    use raven_proto_block::{
        INFO_LEN, Op, REPLY_HEADER_LEN, REQUEST_HEADER_LEN, Request, decode_partition_list,
        decode_reply,
    };
    use raven_proto_fs::WIRE_OPEN_READ;
    use raven_scheme::Client;

    let client = Client::new();
    let mut devices = Vec::new();
    for index in 0..8u32 {
        let path = format!("block:{index}");
        let Ok(handle) = client.open(&path, u32::from(WIRE_OPEN_READ)) else {
            continue;
        };
        let call = |op: Op, limit: usize| -> Result<Vec<u8>, String> {
            let request = Request {
                op,
                sector: 0,
                count: 0,
                data: &[],
            };
            let mut encoded = [0u8; REQUEST_HEADER_LEN];
            let length = request
                .encode(&mut encoded)
                .map_err(|_| format!("{path}: request encode failed"))?;
            let mut response = vec![0u8; (REPLY_HEADER_LEN + limit).max(REPLY_HEADER_LEN + 64)];
            let read = client
                .call(handle, &encoded[..length], &mut response)
                .map_err(|error| format!("{path}: {}", error.description()))?;
            let (status, payload) = decode_reply(&response[..read])
                .map_err(|_| format!("{path}: reply decode failed"))?;
            if status != 0 {
                return Err(format!("{path}: block status {status}"));
            }
            Ok(payload.to_vec())
        };
        let info = match call(Op::Info, INFO_LEN) {
            Ok(info) => info,
            Err(error) => {
                let _ = client.close(handle);
                return Err(error);
            }
        };
        let info = raven_proto_block::BlockInfo::decode(
            info.get(..INFO_LEN)
                .ok_or_else(|| format!("{path}: short block info"))?,
        )
        .map_err(|_| format!("{path}: block info decode failed"))?;
        let partitions = match call(Op::List, 4096) {
            Ok(list) => decode_partition_list(&list)
                .map_err(|_| format!("{path}: partition list decode failed"))?
                .into_iter()
                .map(|record| {
                    let length = usize::from(record.name_len).min(record.name.len());
                    PartitionFact {
                        index: record.index,
                        name: String::from_utf8_lossy(&record.name[..length]).into_owned(),
                        start_lba: record.start_lba,
                        sectors: record.sectors,
                    }
                })
                .collect(),
            Err(error) => {
                let _ = client.close(handle);
                return Err(error);
            }
        };
        let _ = client.close(handle);
        devices.push(BlockFact {
            id: path,
            sectors: info.sectors,
            sector_size: info.sector_size,
            read_only: info.read_only != 0,
            source: "block:",
            partitions,
        });
    }
    Ok(devices)
}

#[cfg(not(target_os = "ravenbsd"))]
fn read_block_scheme() -> Result<Vec<BlockFact>, String> {
    Err("block: scheme is only available on RavenBSD".to_owned())
}

fn read_block_fixture(root: &Path) -> Result<Vec<BlockFact>, String> {
    let block_root = root.join("sys/block");
    let entries = match std::fs::read_dir(&block_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", block_root.display())),
    };
    let mut devices = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("{}: {error}", block_root.display()))?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        let sectors = std::fs::read_to_string(path.join("size"))
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let read_only = std::fs::read_to_string(path.join("ro"))
            .ok()
            .is_some_and(|text| text.trim() == "1");
        let mut partitions = Vec::new();
        if let Ok(children) = std::fs::read_dir(&path) {
            for child in children.flatten() {
                let child_path = child.path();
                if !child_path.is_dir() {
                    continue;
                }
                let name = child.file_name().to_string_lossy().into_owned();
                let child_sectors = std::fs::read_to_string(child_path.join("size"))
                    .ok()
                    .and_then(|text| text.trim().parse::<u64>().ok())
                    .unwrap_or(0);
                let index = name
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u32>()
                    .unwrap_or(0);
                partitions.push(PartitionFact {
                    index,
                    name,
                    start_lba: 0,
                    sectors: child_sectors,
                });
            }
        }
        partitions.sort_by_key(|partition| partition.index);
        devices.push(BlockFact {
            id,
            sectors,
            sector_size: 512,
            read_only,
            source: "/sys/block",
            partitions,
        });
    }
    devices.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(devices)
}

fn read_mounts(root: &Path) -> Result<Vec<MountFact>, String> {
    let path = root.join(MOUNTS_PATH);
    let text =
        std::fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    raven_vfs_core::parse_mounts(&text)
        .map(|entries| {
            entries
                .into_iter()
                .map(|(path, scheme)| MountFact { path, scheme })
                .collect()
        })
        .map_err(|error| format!("{}: {error:?}", path.display()))
}

fn read_interfaces(
    live_schemes: bool,
    proc_interfaces: &[String],
) -> (Vec<InterfaceFact>, (&'static str, String)) {
    if live_schemes {
        match read_net_scheme() {
            Ok(interfaces) if !interfaces.is_empty() => {
                let count = interfaces.len();
                return (
                    interfaces,
                    ("available", format!("net:: {count} interface(s)")),
                );
            }
            Ok(_) => {}
            Err(error) => {
                if proc_interfaces.is_empty() {
                    return (Vec::new(), ("unavailable", error));
                }
                return (
                    proc_interfaces
                        .iter()
                        .map(|name| InterfaceFact {
                            name: name.clone(),
                            mac: None,
                            mtu: None,
                            up: None,
                            link_up: None,
                            loopback: name == "lo",
                            ipv4: None,
                            prefix: None,
                            source: "/proc/net/dev",
                        })
                        .collect(),
                    (
                        "partial",
                        format!("{error}; interface names from /proc/net/dev"),
                    ),
                );
            }
        }
    }
    let interfaces: Vec<InterfaceFact> = proc_interfaces
        .iter()
        .map(|name| InterfaceFact {
            name: name.clone(),
            mac: None,
            mtu: None,
            up: None,
            link_up: None,
            loopback: name == "lo",
            ipv4: None,
            prefix: None,
            source: "/proc/net/dev",
        })
        .collect();
    if interfaces.is_empty() {
        (
            Vec::new(),
            ("unavailable", "/proc/net/dev is unavailable".to_owned()),
        )
    } else {
        (
            interfaces,
            (
                "partial",
                format!("/proc/net/dev: {} interface name(s)", proc_interfaces.len()),
            ),
        )
    }
}

#[cfg(target_os = "ravenbsd")]
fn read_net_scheme() -> Result<Vec<InterfaceFact>, String> {
    use raven_proto_fs::{WIRE_OPEN_READ, WIRE_OPEN_WRITE};
    use raven_proto_net::{IF_LINK_UP, IF_LOOPBACK, IF_UP, IfaceRequest, IfaceResponse};
    use raven_scheme::Client;

    let client = Client::new();
    let control = client
        .open("net:", u32::from(WIRE_OPEN_READ | WIRE_OPEN_WRITE))
        .map_err(|error| format!("net:: {}", error.description()))?;
    let mut encoded = [0u8; 32];
    let length = IfaceRequest::List
        .encode(&mut encoded)
        .map_err(|error| format!("net: encode: {error}"))?;
    let mut response = [0u8; 4096];
    let read = client
        .call(control, &encoded[..length], &mut response)
        .map_err(|error| format!("net: list: {}", error.description()))?;
    let result = IfaceResponse::decode_interface_list(&response[..read])
        .map_err(|error| format!("net: interface list decode: {error}"));
    let _ = client.close(control);
    let interfaces = result?;
    Ok(interfaces
        .into_iter()
        .map(|info| InterfaceFact {
            name: info.name.as_str().to_owned(),
            mac: (info.mac != [0; 6]).then_some(info.mac),
            mtu: Some(info.mtu),
            up: Some(info.flags & IF_UP != 0),
            link_up: Some(info.flags & IF_LINK_UP != 0),
            loopback: info.flags & IF_LOOPBACK != 0 || info.name.as_str() == "lo",
            ipv4: (info.addr != [0; 4]).then_some(info.addr),
            prefix: Some(info.prefix),
            source: "net:",
        })
        .collect())
}

#[cfg(not(target_os = "ravenbsd"))]
fn read_net_scheme() -> Result<Vec<InterfaceFact>, String> {
    Err("net: scheme is only available on RavenBSD".to_owned())
}

fn read_services(root: &Path) -> Result<Vec<ServiceFact>, String> {
    let set = raven_config::load_service_state(root)
        .map_err(|error| format!("cannot load services: {error}"))?;
    let mut services: Vec<ServiceFact> = set
        .manifests
        .into_iter()
        .map(|manifest| ServiceFact {
            name: manifest.name,
            description: manifest.description,
            exec: manifest.exec,
            args: manifest.args,
            needs: manifest.needs,
            provides: manifest.provides,
            enabled: manifest.enable,
            required: manifest.required,
        })
        .collect();
    services.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(services)
}

fn package_status(root: &Path) -> (&'static str, String) {
    let binary = ["usr/bin/rpx", "usr/sbin/rpx"]
        .iter()
        .any(|path| root.join(path).is_file());
    let socket = root.join("run/rpx/helper.sock").is_file();
    match (binary, socket) {
        (false, false) => (
            "unavailable",
            "RPX package authority is absent: no rpx binary and no helper socket".to_owned(),
        ),
        (true, false) => (
            "unavailable",
            "rpx binary exists but the RPX helper JSON API socket is absent".to_owned(),
        ),
        (false, true) => (
            "unavailable",
            "RPX helper socket exists but the rpx binary is absent".to_owned(),
        ),
        (true, true) => (
            "unavailable",
            "RPX helper package inventory is not implemented in this product revision".to_owned(),
        ),
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{} KB", (bytes + 512) / KIB)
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

fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

fn format_pi_serial(serial: u64) -> String {
    format!("{serial:016x}")
}

#[cfg(test)]
#[path = "collect_ut.rs"]
mod tests;
