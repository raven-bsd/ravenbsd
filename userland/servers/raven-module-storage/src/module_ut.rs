// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{
    BlockDevice, LiveStorageBackend, MountEntry, PartitionInfo, StorageBackend, StorageInventory,
    StorageModule,
};
use raven_setup::registry::SetupModule;
use raven_setup::transaction::TransactionSemantics;
use raven_setup::wire::ErrorCode;

#[derive(Clone)]
struct MemoryBackend {
    state: Arc<Mutex<StorageInventory>>,
    calls: Arc<Mutex<Vec<String>>>,
    fail_format: Arc<Mutex<bool>>,
    busy_path: Arc<Mutex<Option<String>>>,
}

impl MemoryBackend {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(StorageInventory {
                devices: vec![BlockDevice {
                    id: "block:0".to_owned(),
                    sectors: 2048,
                    sector_size: 512,
                    read_only: false,
                    source: "block".to_owned(),
                    partitions: vec![PartitionInfo {
                        index: 1,
                        name: "root".to_owned(),
                        start_lba: 64,
                        sectors: 1984,
                    }],
                }],
                mounts: vec![
                    MountEntry {
                        path: "/".to_owned(),
                        scheme: "ufs:".to_owned(),
                    },
                    MountEntry {
                        path: "/tmp".to_owned(),
                        scheme: "tmpfs:".to_owned(),
                    },
                ],
            })),
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_format: Arc::new(Mutex::new(false)),
            busy_path: Arc::new(Mutex::new(None)),
        }
    }
}

impl StorageBackend for MemoryBackend {
    fn inventory(&self) -> Result<StorageInventory, raven_setup::wire::ProtocolError> {
        Ok(self.state.lock().expect("state").clone())
    }

    fn mount(
        &mut self,
        path: &str,
        scheme: &str,
        _policy: u32,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        self.state.lock().expect("state").mounts.push(MountEntry {
            path: path.to_owned(),
            scheme: scheme.to_owned(),
        });
        self.calls
            .lock()
            .expect("calls")
            .push(format!("mount:{path}"));
        Ok(())
    }

    fn unmount(&mut self, path: &str) -> Result<(), raven_setup::wire::ProtocolError> {
        if self.busy_path.lock().expect("busy").as_deref() == Some(path) {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Busy,
                "device or mount point is busy",
            ));
        }
        self.state
            .lock()
            .expect("state")
            .mounts
            .retain(|entry| entry.path != path);
        self.calls
            .lock()
            .expect("calls")
            .push(format!("unmount:{path}"));
        Ok(())
    }

    fn format_device(
        &mut self,
        device: &str,
        filesystem: &str,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        if *self.fail_format.lock().expect("fail") {
            return Err(raven_setup::wire::ProtocolError::new(
                ErrorCode::Apply,
                "simulated formatter failure",
            ));
        }
        self.calls
            .lock()
            .expect("calls")
            .push(format!("format:{device}:{filesystem}"));
        Ok(())
    }

    fn snapshot(&self) -> Result<serde_json::Value, raven_setup::wire::ProtocolError> {
        Ok(json!({
            "mounts": self.state.lock().expect("state").mounts
        }))
    }

    fn restore(
        &mut self,
        snapshot: &serde_json::Value,
    ) -> Result<(), raven_setup::wire::ProtocolError> {
        let mounts: Vec<MountEntry> =
            serde_json::from_value(snapshot["mounts"].clone()).map_err(|error| {
                raven_setup::wire::ProtocolError::new(ErrorCode::Rollback, error.to_string())
            })?;
        self.state.lock().expect("state").mounts = mounts;
        Ok(())
    }
}

#[test]
fn maps_devices_partitions_mounts_and_pages() {
    let mut module = StorageModule::new(MemoryBackend::new());
    let descriptor = module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "storage");
    assert_eq!(
        descriptor
            .pages
            .iter()
            .map(|page| page.id.as_str())
            .collect::<Vec<_>>(),
        vec!["disks", "partitions", "filesystems", "mounts"]
    );
    let probe = module.probe().expect("probe");
    assert_eq!(probe.persistent["devices"][0]["id"], "block:0");
    assert_eq!(
        probe.persistent["devices"][0]["partitions"][0]["name"],
        "root"
    );
    assert_eq!(probe.persistent["mounts"][0]["scheme"], "ufs:");
    let mut draft = probe.persistent.clone();
    let inventory = module
        .invoke(&mut draft, "storage.inventory", &json!({}))
        .expect("inventory");
    assert_eq!(
        inventory.result.expect("result")["devices"][0]["sectors"],
        2048
    );
    for page in ["disks", "partitions", "filesystems", "mounts"] {
        assert!(!module.view(&draft, page).expect("view").nodes.is_empty());
    }
    let error = module
        .invoke(&mut draft, "storage.destroy", &json!({}))
        .expect_err("unknown capability");
    assert_eq!(error.code, ErrorCode::Unavailable);
}

#[test]
fn invalid_targets_and_explicit_irreversible_approval_are_checked() {
    let mut module = StorageModule::new(MemoryBackend::new());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    for arguments in [
        json!({"path": "relative", "scheme": "ramfs:"}),
        json!({"path": "/mnt/../mnt", "scheme": "ramfs:"}),
        json!({"path": "/mnt", "scheme": "ramfs"}),
        json!({"path": "/mnt", "scheme": "ramfs:", "policy": 99}),
    ] {
        let error = module
            .invoke(&mut draft, "storage.mount", &arguments)
            .expect_err("invalid mount");
        assert_eq!(error.code, ErrorCode::Validation);
    }
    let error = module
        .invoke(&mut draft, "storage.unmount", &json!({"path": "/"}))
        .expect_err("root unmount");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(&mut draft, "storage.unmount", &json!({"path": "/missing"}))
        .expect_err("missing mount");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut draft,
            "storage.format",
            &json!({"device": "block:0", "filesystem": "ufs"}),
        )
        .expect_err("missing confirmation");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut draft,
            "storage.format",
            &json!({"device": "block:99", "confirm_erase": true}),
        )
        .expect_err("unknown device");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = module
        .invoke(
            &mut draft,
            "storage.format",
            &json!({"device": "block:0", "filesystem": "ext4", "confirm_erase": true}),
        )
        .expect_err("unsupported fs");
    assert_eq!(error.code, ErrorCode::Validation);
}

#[test]
fn mount_unmount_compensation_format_and_failures_are_reported() {
    let backend = MemoryBackend::new();
    let mut module = StorageModule::new(backend.clone());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "storage.mount",
            &json!({"path": "/mnt", "scheme": "ramfs:"}),
        )
        .expect("stage mount");
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.semantics, TransactionSemantics::Compensating);
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply mount");
    assert!(
        module.probe().expect("mounted").persistent["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "/mnt")
    );
    module.compensate(&prepared).expect("compensate");
    assert!(
        !module.probe().expect("restored").persistent["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "/mnt")
    );

    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "storage.unmount", &json!({"path": "/tmp"}))
        .expect("stage unmount");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply unmount");
    assert!(
        !module.probe().expect("unmounted").persistent["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "/tmp")
    );
    module.compensate(&prepared).expect("restore mount");

    *backend.busy_path.lock().expect("busy") = Some("/tmp".to_owned());
    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(&mut draft, "storage.unmount", &json!({"path": "/tmp"}))
        .expect("stage busy unmount");
    let plan = module.plan(&base, &draft).expect("plan");
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("busy unmount");
    assert_eq!(error.code, ErrorCode::Busy);

    let base = module.probe().expect("probe");
    let mut draft = base.persistent.clone();
    module
        .invoke(
            &mut draft,
            "storage.format",
            &json!({"device": "block:0", "confirm_erase": true}),
        )
        .expect("stage format");
    let plan = module.plan(&base, &draft).expect("plan");
    assert_eq!(plan.semantics, TransactionSemantics::Irreversible);
    assert!(plan.warnings[0].contains("irreversible"));
    assert!(module.validate(&draft).expect("validate").valid);
    let prepared = module.prepare(&draft, &plan.steps).expect("prepare");
    module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply format");
    *backend.fail_format.lock().expect("fail") = true;
    let error = module
        .apply(&draft, &plan.steps, &prepared)
        .expect_err("format failure");
    assert_eq!(error.code, ErrorCode::Apply);
    let calls = backend.calls.lock().expect("calls").clone();
    assert!(calls.contains(&"format:block:0:ufs".to_owned()));
}

#[test]
fn live_backend_roundtrips_mounts_and_maps_sysfs_devices() {
    let root = std::env::temp_dir().join(format!("raven-module-storage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("etc")).expect("etc");
    std::fs::create_dir_all(root.join("sys/block/sda/sda1")).expect("sysfs");
    std::fs::write(root.join("sys/block/sda/size"), "4096\n").expect("size");
    std::fs::write(root.join("sys/block/sda/sda1/size"), "2048\n").expect("part size");
    std::fs::write(root.join("etc/mounts"), "/ ufs:\n/tmp tmpfs:\n").expect("mounts");
    let mut backend = LiveStorageBackend::at(&root);
    let inventory = backend.inventory().expect("inventory");
    assert_eq!(inventory.devices.len(), 1);
    assert_eq!(inventory.devices[0].id, "sda");
    assert_eq!(inventory.devices[0].partitions[0].index, 1);
    assert_eq!(inventory.mounts.len(), 2);
    let snapshot = backend.snapshot().expect("snapshot");
    backend.mount("/mnt", "ramfs:", 0).expect("mount");
    assert_eq!(backend.inventory().expect("inventory").mounts.len(), 3);
    let error = backend.mount("/mnt", "ramfs:", 0).expect_err("duplicate");
    assert_eq!(error.code, ErrorCode::Conflict);
    backend.restore(&snapshot).expect("restore");
    assert_eq!(backend.inventory().expect("inventory").mounts.len(), 2);
    backend.mount("/mnt", "ramfs:", 0).expect("mount again");
    backend.unmount("/mnt").expect("unmount");
    assert_eq!(backend.inventory().expect("inventory").mounts.len(), 2);
    let error = backend
        .format_device("sda", "ufs")
        .expect_err("missing newfs on host root");
    assert_eq!(error.code, ErrorCode::Unavailable);
    let _ = std::fs::remove_dir_all(&root);
}
