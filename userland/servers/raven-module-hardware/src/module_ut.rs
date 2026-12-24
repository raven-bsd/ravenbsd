// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::sync::Arc;

use serde_json::json;

use super::{
    DeviceEntry, DriverEntry, HardwareBackend, HardwareInventory, HardwareModule,
    LiveHardwareBackend,
};
use raven_setup::registry::SetupModule;
use raven_setup::wire::{ErrorCode, ProtocolError};

#[derive(Clone)]
struct MemoryBackend {
    inventory: Arc<HardwareInventory>,
    fail: bool,
}

impl HardwareBackend for MemoryBackend {
    fn inventory(&self) -> Result<HardwareInventory, ProtocolError> {
        if self.fail {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                "simulated hardware inventory failure",
            ));
        }
        Ok((*self.inventory).clone())
    }
}

fn sample() -> HardwareInventory {
    HardwareInventory {
        devices: vec![DeviceEntry {
            id: "0000:01:00.0".to_owned(),
            vendor: Some("0x1106".to_owned()),
            device: Some("0x3483".to_owned()),
            class: Some("0x0c0330".to_owned()),
        }],
        drivers: vec![DriverEntry {
            name: "xhci".to_owned(),
            vendor: 0x1106,
            device: 0x3483,
            compatible: None,
            exec: "/sbin/xhci".to_owned(),
            args: Vec::new(),
            cycles: 1,
        }],
        device_source: "sysfs".to_owned(),
    }
}

#[test]
fn inventory_maps_devices_drivers_and_read_only_pages() {
    let mut module = HardwareModule::new(MemoryBackend {
        inventory: Arc::new(sample()),
        fail: false,
    });
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "hardware");
    assert_eq!(descriptor.pages.len(), 2);
    let probe = module.probe().expect("probe");
    assert_eq!(probe.observed["devices"][0]["vendor"], "0x1106");
    assert_eq!(probe.observed["drivers"][0]["name"], "xhci");
    let devices = module.view(&probe.persistent, "devices").expect("view");
    assert!(
        devices.nodes[0]
            .children
            .iter()
            .any(|node| node.id == "hardware_device_0")
    );
    let drivers = module.view(&probe.persistent, "drivers").expect("view");
    assert!(
        drivers.nodes[0]
            .children
            .iter()
            .any(|node| node.id == "hardware_driver_0")
    );
    let query = module
        .invoke(
            &mut probe.persistent.clone(),
            "hardware.inventory",
            &json!({}),
        )
        .expect("query");
    assert!(query.result.is_some());
    let error = module
        .invoke(
            &mut probe.persistent.clone(),
            "hardware.configure",
            &json!({}),
        )
        .expect_err("unsupported mutation");
    assert_eq!(error.code, ErrorCode::Unsupported);
}

#[test]
fn backend_error_propagates_for_probe_and_inventory() {
    let mut module = HardwareModule::new(MemoryBackend {
        inventory: Arc::new(sample()),
        fail: true,
    });
    assert_eq!(
        module.probe().expect_err("failure").code,
        ErrorCode::Unavailable
    );
    let error = module
        .invoke(&mut json!({}), "hardware.inventory", &json!({}))
        .expect_err("failure");
    assert_eq!(error.code, ErrorCode::Unavailable);
}

#[test]
fn live_backend_maps_driver_table_and_sysfs_devices_and_tolerates_missing_data() {
    let root = std::env::temp_dir().join(format!("raven-module-hardware-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let pci = root.join("pci");
    let device = pci.join("0000:01:00.0");
    std::fs::create_dir_all(&device).expect("dirs");
    std::fs::write(device.join("vendor"), "0x1106\n").expect("vendor");
    std::fs::write(device.join("device"), "0x3483\n").expect("device");
    std::fs::write(device.join("class"), "0x0c0330\n").expect("class");
    let drivers = root.join("drivers.toml");
    std::fs::write(
        &drivers,
        "[[driver]]\nname = \"xhci\"\nvendor = 0x1106\ndevice = 0x3483\nexec = \"/sbin/xhci\"\n",
    )
    .expect("drivers");
    let backend = LiveHardwareBackend::at(&drivers, &pci);
    let inventory = backend.inventory().expect("inventory");
    assert_eq!(inventory.device_source, "sysfs");
    assert_eq!(inventory.devices.len(), 1);
    assert_eq!(inventory.drivers.len(), 1);
    assert_eq!(inventory.drivers[0].name, "xhci");

    let missing = LiveHardwareBackend::at(root.join("missing.toml"), root.join("no-pci"));
    let empty = missing.inventory().expect("empty");
    assert!(empty.devices.is_empty());
    assert!(empty.drivers.is_empty());
    assert_eq!(empty.device_source, "unavailable");
    let _ = std::fs::remove_dir_all(&root);
}
