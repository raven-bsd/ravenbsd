// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Observed hardware/driver inventory from `/etc/drivers.toml` and sysfs/procfs PCI data.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{section_node, text_node};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanStep, ProbeResult, StateCategory, ValidationResult, View,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::manifest::manifest;

/// One observed device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceEntry {
    /// Stable device id/address.
    pub id: String,
    /// PCI vendor id (hex string), when known.
    pub vendor: Option<String>,
    /// PCI device id (hex string), when known.
    pub device: Option<String>,
    /// PCI class (hex string), when known.
    pub class: Option<String>,
}

/// One configured driver entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverEntry {
    /// Driver name.
    pub name: String,
    /// Required PCI vendor id.
    pub vendor: u16,
    /// Required PCI device id.
    pub device: u16,
    /// Optional device-tree compatible string.
    pub compatible: Option<String>,
    /// Executable path.
    pub exec: String,
    /// Driver arguments.
    pub args: Vec<String>,
    /// Cycle count.
    pub cycles: u32,
}

/// Observed hardware inventory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareInventory {
    /// Discovered devices.
    pub devices: Vec<DeviceEntry>,
    /// Configured drivers from `/etc/drivers.toml`.
    pub drivers: Vec<DriverEntry>,
    /// Source used for device discovery.
    pub device_source: String,
}

/// Hardware inventory backend.
pub trait HardwareBackend: Send {
    /// Read current inventory.
    fn inventory(&self) -> Result<HardwareInventory, ProtocolError>;
}

/// Live backend reading `/etc/drivers.toml` and `/sys/bus/pci/devices`.
#[derive(Clone, Debug)]
pub struct LiveHardwareBackend {
    drivers_path: PathBuf,
    pci_root: PathBuf,
}

impl LiveHardwareBackend {
    /// Production paths.
    pub fn new() -> Self {
        Self {
            drivers_path: PathBuf::from("/etc/drivers.toml"),
            pci_root: PathBuf::from("/sys/bus/pci/devices"),
        }
    }

    /// Backend with explicit paths for tests/assembly.
    pub fn at(drivers_path: impl Into<PathBuf>, pci_root: impl Into<PathBuf>) -> Self {
        Self {
            drivers_path: drivers_path.into(),
            pci_root: pci_root.into(),
        }
    }

    /// Driver table path.
    pub fn drivers_path(&self) -> &Path {
        &self.drivers_path
    }

    /// PCI device directory.
    pub fn pci_root(&self) -> &Path {
        &self.pci_root
    }
}

impl Default for LiveHardwareBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareBackend for LiveHardwareBackend {
    fn inventory(&self) -> Result<HardwareInventory, ProtocolError> {
        let drivers = match std::fs::read_to_string(&self.drivers_path) {
            Ok(text) => raven_proto_dev::parse_drivers(&text)
                .map_err(|error| {
                    ProtocolError::new(
                        ErrorCode::Validation,
                        format!(
                            "{}: invalid driver table: {error:?}",
                            self.drivers_path.display()
                        ),
                    )
                })?
                .into_iter()
                .map(|driver| DriverEntry {
                    name: driver.name,
                    vendor: driver.vendor,
                    device: driver.device,
                    compatible: driver.compatible,
                    exec: driver.exec,
                    args: driver.args,
                    cycles: driver.cycles,
                })
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("{}: {error}", self.drivers_path.display()),
                ));
            }
        };
        let (devices, source) = read_pci_devices(&self.pci_root)?;
        Ok(HardwareInventory {
            devices,
            drivers,
            device_source: source,
        })
    }
}

fn read_pci_devices(root: &Path) -> Result<(Vec<DeviceEntry>, String), ProtocolError> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), "unavailable".to_owned()));
        }
        Err(error) => {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("{}: {error}", root.display()),
            ));
        }
    };
    let mut devices = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("{}: {error}", root.display()),
            )
        })?;
        if !entry.path().is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        let read_field = |name: &str| {
            std::fs::read_to_string(entry.path().join(name))
                .ok()
                .map(|text| text.trim().to_owned())
        };
        devices.push(DeviceEntry {
            id,
            vendor: read_field("vendor"),
            device: read_field("device"),
            class: read_field("class"),
        });
    }
    devices.sort_by(|left, right| left.id.cmp(&right.id));
    Ok((devices, "sysfs".to_owned()))
}

/// Hardware module implementation.
pub struct HardwareModule {
    backend: Box<dyn HardwareBackend>,
}

impl HardwareModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl HardwareBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveHardwareBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let inventory = CapabilityDescriptor {
            id: "hardware.inventory".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Show devices and configured drivers".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page("devices", "Devices", 10)?
            .page("drivers", "Drivers", 20)?
            .capability(inventory)
            .map(|builder| builder.build())
    }
}

impl SetupModule for HardwareModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let inventory = self.backend.inventory()?;
        let value = serde_json::to_value(&inventory).map_err(|error| {
            ProtocolError::new(ErrorCode::Operation, format!("hardware inventory: {error}"))
        })?;
        Ok(ProbeResult {
            class: "hardware".to_owned(),
            revision: revision_for(&value),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed: value.clone(),
            running: value.clone(),
            persistent: value,
            differences: Vec::new(),
            updated_at: timestamp(),
        })
    }

    fn view(&self, _draft: &Value, page: &str) -> Result<View, ProtocolError> {
        let inventory = self.backend.inventory()?;
        match page {
            "devices" => {
                let mut children = vec![text_node(
                    "hardware_device_source",
                    "Source",
                    json!(inventory.device_source),
                )?];
                if inventory.devices.is_empty() {
                    children.push(text_node(
                        "hardware_devices_empty",
                        "Devices",
                        json!("no devices reported"),
                    )?);
                }
                for (index, device) in inventory.devices.iter().enumerate() {
                    children.push(text_node(
                        format!("hardware_device_{index}"),
                        device.id.clone(),
                        json!(format!(
                            "vendor={} device={} class={}",
                            device.vendor.as_deref().unwrap_or("unknown"),
                            device.device.as_deref().unwrap_or("unknown"),
                            device.class.as_deref().unwrap_or("unknown")
                        )),
                    )?);
                }
                let section = section_node("hardware_devices_section", "Devices", children)?;
                Ok(ViewBuilder::new("Hardware > Devices")
                    .push(section)?
                    .build())
            }
            "drivers" => {
                let mut children = Vec::new();
                if inventory.drivers.is_empty() {
                    children.push(text_node(
                        "hardware_drivers_empty",
                        "Drivers",
                        json!("no drivers configured"),
                    )?);
                }
                for (index, driver) in inventory.drivers.iter().enumerate() {
                    children.push(text_node(
                        format!("hardware_driver_{index}"),
                        driver.name.clone(),
                        json!(format!(
                            "vendor={:#06x} device={:#06x} exec={} compatible={}",
                            driver.vendor,
                            driver.device,
                            driver.exec,
                            driver.compatible.as_deref().unwrap_or("-")
                        )),
                    )?);
                }
                let section = section_node("hardware_drivers_section", "Drivers", children)?;
                Ok(ViewBuilder::new("Hardware > Drivers")
                    .push(section)?
                    .build())
            }
            other => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown hardware page `{other}`"),
            )),
        }
    }

    fn invoke(
        &mut self,
        _draft: &mut Value,
        capability: &str,
        _arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "hardware.inventory" => Ok(InvokeResult::query(
                serde_json::to_value(self.backend.inventory()?).map_err(|error| {
                    ProtocolError::new(ErrorCode::Operation, format!("hardware inventory: {error}"))
                })?,
            )),
            "hardware.configure" | "hardware.driver.set" => Err(ProtocolError::new(
                ErrorCode::Unsupported,
                "no verified live driver administration API exists",
            )),
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown hardware capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, _draft: &Value) -> Result<ValidationResult, ProtocolError> {
        Ok(ValidationResult {
            valid: true,
            errors: Vec::new(),
            warnings: vec![raven_setup::session::ValidationIssue {
                path: None,
                code: Some("read_only".to_owned()),
                message: "hardware inventory is read-only".to_owned(),
            }],
            draft_revision: "draft".to_owned(),
        })
    }

    fn plan(&self, _base: &ProbeResult, _draft: &Value) -> Result<ModulePlan, ProtocolError> {
        Ok(ModulePlan {
            diff: Vec::new(),
            steps: Vec::new(),
            targets: Vec::new(),
            warnings: vec!["hardware inventory is read-only".to_owned()],
            semantics: TransactionSemantics::Atomic,
            confirmation: None,
        })
    }

    fn prepare(&mut self, _draft: &Value, _steps: &[PlanStep]) -> Result<Value, ProtocolError> {
        Ok(Value::Null)
    }

    fn apply(
        &mut self,
        _draft: &Value,
        _steps: &[PlanStep],
        _prepared: &Value,
    ) -> Result<ModuleApplied, ProtocolError> {
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, _prepared: &Value) -> Result<(), ProtocolError> {
        Ok(())
    }
}

fn revision_for(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_default();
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
