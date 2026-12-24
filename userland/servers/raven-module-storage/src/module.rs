// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Storage inventory and mount/format operations over blockd, vfsd and `/etc/mounts`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use raven_setup::catalog::{CapabilityDescriptor, CapabilityKind, ClassDescriptor};
use raven_setup::registry::{ModuleApplied, ModulePlan, SetupModule};
use raven_setup::sdk::view::{BINDING_EXTENSION, action_node, section_node, text_node};
use raven_setup::sdk::{DescriptorBuilder, ViewBuilder};
use raven_setup::session::{
    InvokeResult, PlanDiffEntry, PlanStep, ProbeResult, StateCategory, ValidationIssue,
    ValidationResult, View,
};
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::{ErrorCode, ProtocolError};

use super::manifest::manifest;

/// One partition record observed from blockd or sysfs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionInfo {
    /// One-based partition index.
    pub index: u32,
    /// Partition label, when present.
    pub name: String,
    /// First sector relative to the disk.
    pub start_lba: u64,
    /// Sector count.
    pub sectors: u64,
}

/// One block device observed from blockd or sysfs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDevice {
    /// Device id (for example `block:0` or `sda`).
    pub id: String,
    /// Capacity in logical sectors.
    pub sectors: u64,
    /// Logical sector size in bytes.
    pub sector_size: u32,
    /// Whether the device is read-only.
    pub read_only: bool,
    /// Discovery source (`block` or `sysfs`).
    pub source: String,
    /// Partitions found on the device.
    pub partitions: Vec<PartitionInfo>,
}

/// One persistent mount-table entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountEntry {
    /// Absolute normalized mount point.
    pub path: String,
    /// Owning scheme, including the trailing colon.
    pub scheme: String,
}

/// Complete observed storage inventory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageInventory {
    /// Block devices.
    pub devices: Vec<BlockDevice>,
    /// Persistent mount table.
    pub mounts: Vec<MountEntry>,
}

impl StorageInventory {
    fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({"devices": [], "mounts": []}))
    }
}

/// Storage backend contract.
pub trait StorageBackend: Send {
    /// Observe devices, partitions and mounts.
    fn inventory(&self) -> Result<StorageInventory, ProtocolError>;
    /// Mount `scheme` at normalized absolute `path`.
    fn mount(&mut self, path: &str, scheme: &str, policy: u32) -> Result<(), ProtocolError>;
    /// Unmount `path`.
    fn unmount(&mut self, path: &str) -> Result<(), ProtocolError>;
    /// Format `device` (irreversible).
    fn format_device(&mut self, device: &str, filesystem: &str) -> Result<(), ProtocolError>;
    /// Capture a compensation snapshot.
    fn snapshot(&self) -> Result<Value, ProtocolError>;
    /// Restore a compensation snapshot.
    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError>;
}

/// Production backend rooted at `/`, directly using `block:`/`file:` on RavenBSD.
#[derive(Clone, Debug)]
pub struct LiveStorageBackend {
    root: PathBuf,
}

impl LiveStorageBackend {
    /// Production backend.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/"),
        }
    }

    /// Backend rooted at `root` for tests and image assembly.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn mounts_path(&self) -> PathBuf {
        self.root.join("etc/mounts")
    }

    fn sys_block_path(&self) -> PathBuf {
        self.root.join("sys/block")
    }

    fn format_tool(&self) -> PathBuf {
        self.root.join("sbin/newfs")
    }

    fn read_mounts(&self) -> Result<Vec<MountEntry>, ProtocolError> {
        let text = match std::fs::read_to_string(self.mounts_path()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("cannot read {}: {error}", self.mounts_path().display()),
                ));
            }
        };
        let parsed = raven_vfs_core::parse_mounts(&text).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Validation,
                format!("invalid /etc/mounts: {}", error.description()),
            )
        })?;
        Ok(parsed
            .into_iter()
            .map(|(path, scheme)| MountEntry { path, scheme })
            .collect())
    }

    fn write_mounts(&self, entries: &[MountEntry]) -> Result<(), ProtocolError> {
        let mut text = String::from(
            "# Managed by raven-module-storage; one normalized path and scheme per line.\n",
        );
        for entry in entries {
            text.push_str(&format!("{} {}\n", entry.path, entry.scheme));
        }
        write_atomic(&self.mounts_path(), &text)
    }
}

impl Default for LiveStorageBackend {
    fn default() -> Self {
        Self::new()
    }
}

fn write_atomic(path: &Path, text: &str) -> Result<(), ProtocolError> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ProtocolError::new(
                ErrorCode::Apply,
                format!("cannot create {}: {error}", parent.display()),
            )
        })?;
    }
    let temp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("mounts"),
        std::process::id()
    ));
    let result = (|| -> Result<(), ProtocolError> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temp)
            .map_err(|error| {
                ProtocolError::new(ErrorCode::Apply, format!("mounts temp: {error}"))
            })?;
        file.write_all(text.as_bytes()).map_err(|error| {
            ProtocolError::new(ErrorCode::Apply, format!("mounts write: {error}"))
        })?;
        file.sync_all().map_err(|error| {
            ProtocolError::new(ErrorCode::Apply, format!("mounts sync: {error}"))
        })?;
        drop(file);
        std::fs::rename(&temp, path).map_err(|error| {
            ProtocolError::new(ErrorCode::Apply, format!("mounts rename: {error}"))
        })?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(not(target_os = "ravenbsd"))]
fn sysfs_devices(root: &Path) -> Result<Vec<BlockDevice>, ProtocolError> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot read {}: {error}", root.display()),
            ));
        }
    };
    let mut devices = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("cannot read {}: {error}", root.display()),
            )
        })?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        let read_trim = |name: &str| {
            std::fs::read_to_string(path.join(name))
                .ok()
                .map(|text| text.trim().to_owned())
        };
        let sectors = read_trim("size")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        let read_only = read_trim("ro").is_some_and(|value| value == "1");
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
                partitions.push(PartitionInfo {
                    index,
                    name,
                    start_lba: 0,
                    sectors: child_sectors,
                });
            }
        }
        partitions.sort_by_key(|partition| partition.index);
        devices.push(BlockDevice {
            id,
            sectors,
            sector_size: 512,
            read_only,
            source: "sysfs".to_owned(),
            partitions,
        });
    }
    devices.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(devices)
}

impl StorageBackend for LiveStorageBackend {
    fn inventory(&self) -> Result<StorageInventory, ProtocolError> {
        let mounts = self.read_mounts()?;
        let devices = live_block_devices(&self.sys_block_path())?;
        Ok(StorageInventory { devices, mounts })
    }

    fn mount(&mut self, path: &str, scheme: &str, policy: u32) -> Result<(), ProtocolError> {
        validate_mount_target(path, scheme, policy)?;
        let mut mounts = self.read_mounts()?;
        if mounts.iter().any(|entry| entry.path == path) {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                format!("mount point `{path}` already exists"),
            ));
        }
        live_mount(path, scheme, policy)?;
        mounts.push(MountEntry {
            path: path.to_owned(),
            scheme: scheme.to_owned(),
        });
        mounts.sort_by(|left, right| left.path.cmp(&right.path));
        self.write_mounts(&mounts)
    }

    fn unmount(&mut self, path: &str) -> Result<(), ProtocolError> {
        validate_unmount_target(path)?;
        let mut mounts = self.read_mounts()?;
        if !mounts.iter().any(|entry| entry.path == path) {
            return Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("`{path}` is not present in the mount table"),
            ));
        }
        if mounts
            .iter()
            .any(|entry| entry.path != path && entry.path.starts_with(&format!("{path}/")))
        {
            return Err(ProtocolError::new(
                ErrorCode::Busy,
                format!("`{path}` has child mounts"),
            ));
        }
        live_unmount(path)?;
        mounts.retain(|entry| entry.path != path);
        self.write_mounts(&mounts)
    }

    fn format_device(&mut self, device: &str, filesystem: &str) -> Result<(), ProtocolError> {
        if filesystem != "ufs" {
            return Err(ProtocolError::new(
                ErrorCode::Unsupported,
                format!("filesystem `{filesystem}` is not supported by the native formatter"),
            ));
        }
        let tool = self.format_tool();
        let status = std::process::Command::new(&tool)
            .args(["-O", "2", device])
            .status()
            .map_err(|error| {
                ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("cannot execute {}: {error}", tool.display()),
                )
            })?;
        if !status.success() {
            return Err(ProtocolError::new(
                ErrorCode::Apply,
                format!(
                    "{} failed formatting `{device}` (status {status})",
                    tool.display()
                ),
            ));
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<Value, ProtocolError> {
        let mounts = self.read_mounts()?;
        Ok(json!({"mounts": mounts}))
    }

    fn restore(&mut self, snapshot: &Value) -> Result<(), ProtocolError> {
        let mounts: Vec<MountEntry> =
            serde_json::from_value(snapshot.get("mounts").cloned().ok_or_else(|| {
                ProtocolError::new(ErrorCode::Rollback, "missing mounts snapshot")
            })?)
            .map_err(|error| ProtocolError::new(ErrorCode::Rollback, error.to_string()))?;
        let current = self.read_mounts().unwrap_or_default();
        restore_live_mounts(&current, &mounts)?;
        self.write_mounts(&mounts)
    }
}

#[cfg(target_os = "ravenbsd")]
fn live_block_devices(_sys_block: &Path) -> Result<Vec<BlockDevice>, ProtocolError> {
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
        let call = |op: Op, limit: usize| -> Result<Vec<u8>, ProtocolError> {
            let request = Request {
                op,
                sector: 0,
                count: 0,
                data: &[],
            };
            let mut encoded = [0u8; REQUEST_HEADER_LEN];
            let length = request.encode(&mut encoded).map_err(|_| {
                ProtocolError::new(ErrorCode::Operation, "block request encode failed")
            })?;
            let mut response = vec![0u8; (REPLY_HEADER_LEN + limit).max(REPLY_HEADER_LEN + 64)];
            let read = client
                .call(handle, &encoded[..length], &mut response)
                .map_err(|error| {
                    ProtocolError::new(
                        ErrorCode::Unavailable,
                        format!("{path}: {}", error.description()),
                    )
                })?;
            let (status, payload) = decode_reply(&response[..read])
                .map_err(|_| ProtocolError::new(ErrorCode::Proto, "block reply decode failed"))?;
            if status != 0 {
                return Err(ProtocolError::new(
                    ErrorCode::Apply,
                    format!("{path}: block status {status}"),
                ));
            }
            Ok(payload.to_vec())
        };
        let info = call(Op::Info, INFO_LEN)?;
        let info = raven_proto_block::BlockInfo::decode(
            info.get(..INFO_LEN)
                .ok_or_else(|| ProtocolError::new(ErrorCode::Operation, "short block info"))?,
        )
        .map_err(|_| ProtocolError::new(ErrorCode::Operation, "block info decode failed"))?;
        let list = call(Op::List, 4096)?;
        let records = decode_partition_list(&list).map_err(|_| {
            ProtocolError::new(ErrorCode::Operation, "partition list decode failed")
        })?;
        let _ = client.close(handle);
        devices.push(BlockDevice {
            id: path,
            sectors: info.sectors,
            sector_size: info.sector_size,
            read_only: info.read_only != 0,
            source: "block".to_owned(),
            partitions: records.iter().map(partition_from_record).collect(),
        });
    }
    Ok(devices)
}

#[cfg(target_os = "ravenbsd")]
fn partition_from_record(record: &raven_proto_block::PartitionRecord) -> PartitionInfo {
    let length = usize::from(record.name_len).min(record.name.len());
    PartitionInfo {
        index: record.index,
        name: String::from_utf8_lossy(&record.name[..length]).into_owned(),
        start_lba: record.start_lba,
        sectors: record.sectors,
    }
}

#[cfg(not(target_os = "ravenbsd"))]
fn live_block_devices(sys_block: &Path) -> Result<Vec<BlockDevice>, ProtocolError> {
    sysfs_devices(sys_block)
}

#[cfg(target_os = "ravenbsd")]
fn live_mount(path: &str, scheme: &str, policy: u32) -> Result<(), ProtocolError> {
    use raven_proto_fs::{Call, CallRequest, CallResponse, WIRE_OPEN_READ};
    use raven_scheme::Client;

    let client = Client::new();
    let handle = client
        .open("file:/", u32::from(WIRE_OPEN_READ))
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("file:/: {}", error.description()),
            )
        })?;
    let request = CallRequest::new(Call::Mount {
        path: path.as_bytes(),
        scheme: scheme.as_bytes(),
        policy,
    });
    let mut response = [0u8; 16];
    let result = client.call_typed(handle, &request, &mut response);
    let _ = client.close(handle);
    let read = result.map_err(|error| {
        ProtocolError::new(
            ErrorCode::Apply,
            format!("mount {path}: {}", error.description()),
        )
    })?;
    match CallResponse::decode(request.op(), &response[..read]) {
        Ok(CallResponse::Status(0)) => Ok(()),
        Ok(CallResponse::Status(status)) => Err(ProtocolError::new(
            ErrorCode::Apply,
            format!("mount {path}: status {status}"),
        )),
        _ => Err(ProtocolError::new(
            ErrorCode::Proto,
            format!("mount {path}: invalid response"),
        )),
    }
}

#[cfg(not(target_os = "ravenbsd"))]
fn live_mount(_path: &str, _scheme: &str, _policy: u32) -> Result<(), ProtocolError> {
    Ok(())
}

#[cfg(target_os = "ravenbsd")]
fn live_unmount(path: &str) -> Result<(), ProtocolError> {
    use raven_proto_fs::{Call, CallRequest, CallResponse, WIRE_OPEN_READ};
    use raven_scheme::Client;

    let client = Client::new();
    let handle = client
        .open("file:/", u32::from(WIRE_OPEN_READ))
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("file:/: {}", error.description()),
            )
        })?;
    let request = CallRequest::new(Call::Umount {
        path: path.as_bytes(),
    });
    let mut response = [0u8; 16];
    let result = client.call_typed(handle, &request, &mut response);
    let _ = client.close(handle);
    let read = result.map_err(|error| {
        ProtocolError::new(
            ErrorCode::Apply,
            format!("umount {path}: {}", error.description()),
        )
    })?;
    match CallResponse::decode(request.op(), &response[..read]) {
        Ok(CallResponse::Status(0)) => Ok(()),
        Ok(CallResponse::Status(status)) => Err(ProtocolError::new(
            ErrorCode::Apply,
            format!("umount {path}: status {status}"),
        )),
        _ => Err(ProtocolError::new(
            ErrorCode::Proto,
            format!("umount {path}: invalid response"),
        )),
    }
}

#[cfg(not(target_os = "ravenbsd"))]
fn live_unmount(_path: &str) -> Result<(), ProtocolError> {
    Ok(())
}

#[cfg(target_os = "ravenbsd")]
fn restore_live_mounts(current: &[MountEntry], target: &[MountEntry]) -> Result<(), ProtocolError> {
    for entry in current {
        if !target.iter().any(|candidate| candidate.path == entry.path) {
            live_unmount(&entry.path)?;
        }
    }
    for entry in target {
        if !current.iter().any(|candidate| candidate.path == entry.path) {
            live_mount(&entry.path, &entry.scheme, 0)?;
        }
    }
    Ok(())
}

#[cfg(not(target_os = "ravenbsd"))]
fn restore_live_mounts(
    _current: &[MountEntry],
    _target: &[MountEntry],
) -> Result<(), ProtocolError> {
    Ok(())
}

fn validate_mount_target(path: &str, scheme: &str, policy: u32) -> Result<(), ProtocolError> {
    if raven_vfs_core::normalized(path).ok().as_deref() != Some(path) {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("mount point `{path}` must be an absolute normalized path"),
        ));
    }
    if !raven_vfs_core::valid_scheme(scheme) {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("invalid mount scheme `{scheme}`"),
        ));
    }
    if policy & !3 != 0 {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("unsupported mount policy flags {policy}"),
        ));
    }
    Ok(())
}

fn validate_unmount_target(path: &str) -> Result<(), ProtocolError> {
    if path == "/" {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            "cannot unmount the root filesystem",
        ));
    }
    if raven_vfs_core::normalized(path).ok().as_deref() != Some(path) {
        return Err(ProtocolError::new(
            ErrorCode::Validation,
            format!("mount point `{path}` must be an absolute normalized path"),
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
enum StorageAction {
    Mount {
        path: String,
        scheme: String,
        policy: u32,
    },
    Unmount {
        path: String,
    },
    Format {
        device: String,
        filesystem: String,
    },
}

impl StorageAction {
    fn kind(&self) -> &'static str {
        match self {
            Self::Mount { .. } => "mount",
            Self::Unmount { .. } => "unmount",
            Self::Format { .. } => "format",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Mount { path, .. } | Self::Unmount { path } => format!("storage.mount:{path}"),
            Self::Format { device, .. } => format!("storage.device:{device}"),
        }
    }

    fn semantics(&self) -> TransactionSemantics {
        match self {
            Self::Mount { .. } | Self::Unmount { .. } => TransactionSemantics::Compensating,
            Self::Format { .. } => TransactionSemantics::Irreversible,
        }
    }
}

/// Storage module implementation.
pub struct StorageModule {
    backend: Box<dyn StorageBackend>,
}

impl StorageModule {
    /// Construct with an explicit backend.
    pub fn new(backend: impl StorageBackend + 'static) -> Self {
        Self {
            backend: Box::new(backend),
        }
    }

    /// Construct the live module.
    pub fn live() -> Self {
        Self::new(LiveStorageBackend::new())
    }

    fn descriptor_inner() -> Result<ClassDescriptor, ProtocolError> {
        let manifest = manifest();
        let inventory = CapabilityDescriptor {
            id: "storage.inventory".to_owned(),
            kind: CapabilityKind::Query,
            summary: "Observe block devices, partitions and mounts".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            semantics: None,
            confirmed_commit: None,
        };
        let mount = CapabilityDescriptor {
            id: "storage.mount".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Mount a scheme at an absolute path".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "scheme": {"type": "string"},
                    "policy": {"type": "integer", "minimum": 0, "maximum": 3}
                },
                "required": ["path", "scheme"],
                "additionalProperties": false
            }),
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        };
        let unmount = CapabilityDescriptor {
            id: "storage.unmount".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Unmount a mount point".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
                "additionalProperties": false
            }),
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: None,
        };
        let format = CapabilityDescriptor {
            id: "storage.format".to_owned(),
            kind: CapabilityKind::Mutation,
            summary: "Irreversibly format a block device (requires confirm_erase=true)".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "device": {"type": "string"},
                    "filesystem": {"type": "string", "enum": ["ufs"]},
                    "confirm_erase": {"type": "boolean"}
                },
                "required": ["device", "confirm_erase"],
                "additionalProperties": false
            }),
            semantics: Some(TransactionSemantics::Irreversible),
            confirmed_commit: None,
        };
        DescriptorBuilder::new(&manifest)?
            .state_model(vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ])?
            .page("disks", "Disks", 10)?
            .page("partitions", "Partitions", 20)?
            .page("filesystems", "Filesystems", 30)?
            .page("mounts", "Mounts", 40)?
            .capability(inventory)?
            .capability(mount)?
            .capability(unmount)?
            .capability(format)
            .map(|builder| builder.build())
    }

    fn persistent_from_inventory(inventory: &StorageInventory) -> Value {
        json!({
            "devices": inventory.devices,
            "mounts": inventory.mounts,
            "action": null
        })
    }

    fn parse_action(capability: &str, arguments: &Value) -> Result<StorageAction, ProtocolError> {
        let object = arguments.as_object().ok_or_else(|| {
            ProtocolError::new(ErrorCode::Validation, "storage arguments must be an object")
        })?;
        let reject_unknown = |allowed: &[&str]| -> Result<(), ProtocolError> {
            for key in object.keys() {
                if !allowed.contains(&key.as_str()) {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("unknown storage argument `{key}`"),
                    ));
                }
            }
            Ok(())
        };
        match capability {
            "storage.mount" => {
                reject_unknown(&["path", "scheme", "policy"])?;
                let path = object
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "path is required"))?
                    .to_owned();
                let scheme = object
                    .get("scheme")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "scheme is required"))?
                    .to_owned();
                let policy = match object.get("policy") {
                    None => 0,
                    Some(value) => value
                        .as_u64()
                        .and_then(|value| u32::try_from(value).ok())
                        .ok_or_else(|| {
                            ProtocolError::new(ErrorCode::Validation, "policy must be 0..=3")
                        })?,
                };
                validate_mount_target(&path, &scheme, policy)?;
                Ok(StorageAction::Mount {
                    path,
                    scheme,
                    policy,
                })
            }
            "storage.unmount" => {
                reject_unknown(&["path"])?;
                let path = object
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "path is required"))?
                    .to_owned();
                validate_unmount_target(&path)?;
                Ok(StorageAction::Unmount { path })
            }
            "storage.format" => {
                reject_unknown(&["device", "filesystem", "confirm_erase"])?;
                let device = object
                    .get("device")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ProtocolError::new(ErrorCode::Validation, "device is required"))?
                    .to_owned();
                if device.is_empty() {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "device must not be empty",
                    ));
                }
                let filesystem = object
                    .get("filesystem")
                    .and_then(Value::as_str)
                    .unwrap_or("ufs")
                    .to_owned();
                if filesystem != "ufs" {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("unsupported filesystem `{filesystem}`"),
                    ));
                }
                if object.get("confirm_erase").and_then(Value::as_bool) != Some(true) {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        "irreversible format requires explicit confirm_erase=true",
                    ));
                }
                Ok(StorageAction::Format { device, filesystem })
            }
            other => Err(ProtocolError::new(
                ErrorCode::Validation,
                format!("unsupported storage action `{other}`"),
            )),
        }
    }

    fn validate_action_against(&self, action: &StorageAction) -> Result<(), ProtocolError> {
        let inventory = self.backend.inventory()?;
        match action {
            StorageAction::Mount { path, .. } => {
                if inventory.mounts.iter().any(|entry| entry.path == *path) {
                    return Err(ProtocolError::new(
                        ErrorCode::Conflict,
                        format!("mount point `{path}` already exists"),
                    ));
                }
            }
            StorageAction::Unmount { path } => {
                if !inventory.mounts.iter().any(|entry| entry.path == *path) {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("`{path}` is not present in the mount table"),
                    ));
                }
                if inventory
                    .mounts
                    .iter()
                    .any(|entry| entry.path != *path && entry.path.starts_with(&format!("{path}/")))
                {
                    return Err(ProtocolError::new(
                        ErrorCode::Busy,
                        format!("`{path}` has child mounts"),
                    ));
                }
            }
            StorageAction::Format { device, .. } => {
                let Some(found) = inventory
                    .devices
                    .iter()
                    .find(|candidate| candidate.id == *device)
                else {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("unknown block device `{device}`"),
                    ));
                };
                if found.read_only {
                    return Err(ProtocolError::new(
                        ErrorCode::Validation,
                        format!("block device `{device}` is read-only"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn draft_action(draft: &Value) -> Option<&Value> {
        draft.get("action").filter(|value| !value.is_null())
    }

    fn parse_staged(capability: &str, arguments: &Value) -> Result<StorageAction, ProtocolError> {
        Self::parse_action(capability, arguments)
    }
}

impl SetupModule for StorageModule {
    fn descriptor(&self) -> Result<ClassDescriptor, ProtocolError> {
        Self::descriptor_inner()
    }

    fn probe(&self) -> Result<ProbeResult, ProtocolError> {
        let inventory = self.backend.inventory()?;
        let persistent = Self::persistent_from_inventory(&inventory);
        Ok(ProbeResult {
            class: "storage".to_owned(),
            revision: revision_for(&persistent),
            state_model: vec![
                StateCategory::Observed,
                StateCategory::Running,
                StateCategory::Persistent,
                StateCategory::Candidate,
            ],
            observed: persistent.clone(),
            running: persistent.clone(),
            persistent,
            differences: Vec::new(),
            updated_at: timestamp(),
        })
    }

    fn view(&self, draft: &Value, page: &str) -> Result<View, ProtocolError> {
        let inventory = self.backend.inventory()?;
        let (title, children) = match page {
            "disks" => {
                let mut children = Vec::new();
                for (index, device) in inventory.devices.iter().enumerate() {
                    let mut node = text_node(
                        format!("storage_disk_{index}"),
                        device.id.clone(),
                        json!(format!(
                            "sectors={} sector_size={} read_only={} source={}",
                            device.sectors, device.sector_size, device.read_only, device.source
                        )),
                    )?;
                    node.extensions.insert(
                        BINDING_EXTENSION.to_owned(),
                        json!({"capability": "storage.inventory", "arguments": {}}),
                    );
                    children.push(node);
                }
                if children.is_empty() {
                    children.push(text_node(
                        "storage_disks_empty",
                        "Disks",
                        json!("no block devices reported"),
                    )?);
                }
                ("Storage > Disks", children)
            }
            "partitions" => {
                let mut children = Vec::new();
                let mut count = 0usize;
                for device in &inventory.devices {
                    for partition in &device.partitions {
                        children.push(text_node(
                            format!("storage_partition_{count}"),
                            format!("{}p{}", device.id, partition.index),
                            json!(format!(
                                "label={} start_lba={} sectors={}",
                                partition.name, partition.start_lba, partition.sectors
                            )),
                        )?);
                        count += 1;
                    }
                }
                if children.is_empty() {
                    children.push(text_node(
                        "storage_partitions_empty",
                        "Partitions",
                        json!("no partitions reported"),
                    )?);
                }
                ("Storage > Partitions", children)
            }
            "filesystems" => {
                let mut schemes: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
                for entry in &inventory.mounts {
                    schemes
                        .entry(entry.scheme.as_str())
                        .or_default()
                        .push(entry.path.as_str());
                }
                let mut children = Vec::new();
                for (scheme, paths) in schemes {
                    children.push(text_node(
                        format!("storage_fs_{}", scheme.trim_end_matches(':')),
                        scheme,
                        json!(format!("mounted at {}", paths.join(", "))),
                    )?);
                }
                if children.is_empty() {
                    children.push(text_node(
                        "storage_filesystems_empty",
                        "Filesystems",
                        json!("no mounted filesystems reported"),
                    )?);
                }
                ("Storage > Filesystems", children)
            }
            "mounts" => {
                let mut children = Vec::new();
                for (index, entry) in inventory.mounts.iter().enumerate() {
                    children.push(text_node(
                        format!("storage_mount_{index}"),
                        entry.path.clone(),
                        json!(entry.scheme),
                    )?);
                }
                if children.is_empty() {
                    children.push(text_node(
                        "storage_mounts_empty",
                        "Mounts",
                        json!("no mounts reported"),
                    )?);
                }
                if let Some(action) = Self::draft_action(draft) {
                    let capability = action
                        .get("capability")
                        .and_then(Value::as_str)
                        .unwrap_or("storage.mount");
                    let arguments = action.get("arguments").cloned().unwrap_or(Value::Null);
                    children.push(action_node(
                        "storage_apply",
                        "Apply storage action",
                        capability,
                        Some(arguments),
                    )?);
                }
                ("Storage > Mounts", children)
            }
            other => {
                return Err(ProtocolError::new(
                    ErrorCode::Unavailable,
                    format!("unknown storage page `{other}`"),
                ));
            }
        };
        let section = section_node("storage_section", title, children)?;
        Ok(ViewBuilder::new(title).push(section)?.build())
    }

    fn invoke(
        &mut self,
        draft: &mut Value,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        match capability {
            "storage.inventory" => Ok(InvokeResult::query(self.backend.inventory()?.to_value())),
            "storage.mount" | "storage.unmount" | "storage.format" => {
                let action = Self::parse_action(capability, arguments)?;
                self.validate_action_against(&action)?;
                if !draft.is_object() {
                    *draft = Self::persistent_from_inventory(&self.backend.inventory()?);
                }
                if let Some(object) = draft.as_object_mut() {
                    object.insert(
                        "action".to_owned(),
                        json!({"capability": capability, "arguments": arguments}),
                    );
                }
                Ok(InvokeResult::mutation("draft"))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::Unavailable,
                format!("unknown storage capability `{capability}`"),
            )),
        }
    }

    fn validate(&self, draft: &Value) -> Result<ValidationResult, ProtocolError> {
        let Some(action) = Self::draft_action(draft) else {
            return Ok(ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            });
        };
        let capability = action
            .get("capability")
            .and_then(Value::as_str)
            .unwrap_or("");
        let arguments = action.get("arguments").unwrap_or(&Value::Null);
        let result = Self::parse_staged(capability, arguments)
            .and_then(|parsed| self.validate_action_against(&parsed));
        Ok(match result {
            Ok(()) => ValidationResult {
                valid: true,
                errors: Vec::new(),
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            },
            Err(error) => ValidationResult {
                valid: false,
                errors: vec![ValidationIssue {
                    path: Some("action".to_owned()),
                    code: Some("invalid".to_owned()),
                    message: error.message,
                }],
                warnings: Vec::new(),
                draft_revision: "draft".to_owned(),
            },
        })
    }

    fn plan(&self, _base: &ProbeResult, draft: &Value) -> Result<ModulePlan, ProtocolError> {
        let Some(value) = Self::draft_action(draft) else {
            return Ok(ModulePlan {
                diff: Vec::new(),
                steps: Vec::new(),
                targets: Vec::new(),
                warnings: Vec::new(),
                semantics: TransactionSemantics::Atomic,
                confirmation: None,
            });
        };
        let capability = value
            .get("capability")
            .and_then(Value::as_str)
            .unwrap_or("");
        let arguments = value.get("arguments").unwrap_or(&Value::Null);
        let action = Self::parse_staged(capability, arguments)?;
        self.validate_action_against(&action)?;
        let warnings = if matches!(action, StorageAction::Format { .. }) {
            vec!["this action is irreversible and cannot be rolled back".to_owned()]
        } else {
            Vec::new()
        };
        Ok(ModulePlan {
            diff: vec![PlanDiffEntry {
                target: action.target(),
                action: action.kind().to_owned(),
                field: None,
                before: None,
                after: Some(arguments.clone()),
                sensitive: false,
            }],
            steps: vec![PlanStep {
                step_id: format!("storage.{}", action.kind()),
                owner: "raven-module-storage".to_owned(),
                target: action.target(),
                action: action.kind().to_owned(),
                field: None,
                before: None,
                after: Some(arguments.clone()),
                sensitive: false,
                semantics: action.semantics(),
                resources: vec![action.target()],
                depends_on: Vec::new(),
            }],
            targets: vec![action.target()],
            warnings,
            semantics: action.semantics(),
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
        let Some(value) = Self::draft_action(draft) else {
            return Ok(ModuleApplied {
                applied: true,
                message: None,
            });
        };
        let capability = value
            .get("capability")
            .and_then(Value::as_str)
            .unwrap_or("");
        let arguments = value.get("arguments").unwrap_or(&Value::Null);
        match Self::parse_staged(capability, arguments)? {
            StorageAction::Mount {
                path,
                scheme,
                policy,
            } => {
                self.backend.mount(&path, &scheme, policy)?;
                let inventory = self.backend.inventory()?;
                if !inventory
                    .mounts
                    .iter()
                    .any(|entry| entry.path == path && entry.scheme == scheme)
                {
                    return Err(ProtocolError::new(
                        ErrorCode::Apply,
                        format!("mount verification failed for `{path}`"),
                    ));
                }
            }
            StorageAction::Unmount { path } => {
                self.backend.unmount(&path)?;
                let inventory = self.backend.inventory()?;
                if inventory.mounts.iter().any(|entry| entry.path == path) {
                    return Err(ProtocolError::new(
                        ErrorCode::Apply,
                        format!("unmount verification failed for `{path}`"),
                    ));
                }
            }
            StorageAction::Format { device, filesystem } => {
                self.backend.format_device(&device, &filesystem)?;
            }
        }
        Ok(ModuleApplied {
            applied: true,
            message: None,
        })
    }

    fn compensate(&mut self, prepared: &Value) -> Result<(), ProtocolError> {
        self.backend.restore(prepared)
    }
}

fn revision_for(persistent: &Value) -> String {
    let text = serde_json::to_string(persistent).unwrap_or_default();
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
