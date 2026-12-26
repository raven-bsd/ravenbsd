// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{HardwareBackend, HardwareModule};
use crate::asset::AssetMetadata;
use crate::model::{Ci, CmdbInventory};
use crate::store::CmdbStore;
use crate::views::{CAP_ASSET, CAP_SNAPSHOT};
use raven_setup::registry::SetupModule;
use raven_setup::wire::{ErrorCode, ProtocolError};

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(tag: &str) -> Self {
        let unique = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!(
            "raven-cmdb-module-{tag}-{}-{unique}",
            std::process::id()
        )))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct TestBackend {
    inventory: Arc<Mutex<CmdbInventory>>,
    store: CmdbStore,
    fail: bool,
}

impl HardwareBackend for TestBackend {
    fn inventory(&self) -> Result<CmdbInventory, ProtocolError> {
        if self.fail {
            return Err(ProtocolError::new(
                ErrorCode::Unavailable,
                "simulated hardware inventory failure",
            ));
        }
        Ok(self.inventory.lock().expect("inventory").clone())
    }

    fn store(&self) -> &CmdbStore {
        &self.store
    }
}

fn sample_inventory() -> CmdbInventory {
    let at = "2026-01-02T03:04:05Z";
    let mut inv = CmdbInventory::new(at);
    inv.add_ci(
        Ci::new("system:host", "system", "raven", "test", at)
            .with("Hostname", "raven", "test")
            .with("Architecture", "x86_64", "test")
            .with("Kernel", "RavenBSD 0.1", "test"),
    );
    inv.add_ci(
        Ci::new("os:image", "operating_system", "RavenBSD", "test", at)
            .with("Name", "RavenBSD", "test")
            .with("Version", "0.1", "test"),
    );
    inv.add_ci(
        Ci::new("board:main", "board", "Test board", "test", at)
            .with("Model", "Test Model", "test")
            .with("Serial number", "serial-a", "test"),
    );
    inv.add_ci(
        Ci::new("cpu:package0", "cpu", "Test CPU", "test", at)
            .with("Model", "Test CPU", "test")
            .missing("Serial number", "CPU cores do not expose a serial number"),
    );
    inv.add_ci(
        Ci::new("memory:main", "memory", "System memory", "test", at).with(
            "Usable memory",
            "1 GB",
            "test",
        ),
    );
    inv.add_ci(
        Ci::new("pci:00:02.0", "pci_device", "00:02.0", "test", at)
            .with("Vendor", "0x1af4", "test")
            .with("Device", "0x1041", "test"),
    );
    inv.add_ci(
        Ci::new("driver:virtio-net", "driver", "virtio-net", "test", at)
            .with("Executable", "/usr/libexec/virtio-net", "test")
            .missing("Version", "driver table does not declare a version"),
    );
    inv.add_ci(
        Ci::new("storage:block:0", "storage_device", "block:0", "test", at)
            .with("Capacity", "8 GB", "test")
            .missing("Model", "storage backend does not expose device identity"),
    );
    inv.add_ci(
        Ci::new("net:eth0", "network_interface", "eth0", "test", at).with(
            "Type",
            "Ethernet/network",
            "test",
        ),
    );
    inv.add_ci(
        Ci::new("service:sysd", "service", "sysd", "test", at).with("Enabled", "Enabled", "test"),
    );
    inv.relate("driver:virtio-net", "binds_to", "pci:00:02.0", "test");
    inv.add_source("Packages", "unavailable", "RPX package authority is absent");
    inv.finish()
}

struct Fixture {
    root: TempRoot,
    inventory: Arc<Mutex<CmdbInventory>>,
    store: CmdbStore,
    module: HardwareModule,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let root = TempRoot::new(tag);
        let inventory = Arc::new(Mutex::new(sample_inventory()));
        let store = CmdbStore::at(root.path());
        let backend = TestBackend {
            inventory: Arc::clone(&inventory),
            store: store.clone(),
            fail: false,
        };
        let module = HardwareModule::new(backend);
        Self {
            root,
            inventory,
            store,
            module,
        }
    }

    fn root(&self) -> &Path {
        self.root.path()
    }

    fn set_serial(&self, serial: &str) {
        let mut inventory = self.inventory.lock().expect("inventory");
        let board = inventory
            .cis
            .iter_mut()
            .find(|ci| ci.id == "board:main")
            .expect("board");
        board
            .attributes
            .get_mut("Serial number")
            .expect("serial")
            .value = serial.to_owned();
    }
}

fn find_node<'a>(
    nodes: &'a [raven_setup::session::ViewNode],
    id: &str,
) -> Option<&'a raven_setup::session::ViewNode> {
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

#[test]
fn descriptor_and_pages_expose_the_host_cmdb() {
    let mut fixture = Fixture::new("pages");
    let descriptor = fixture.module.descriptor().expect("descriptor");
    assert_eq!(descriptor.id, "hardware");
    let page_ids: Vec<&str> = descriptor
        .pages
        .iter()
        .map(|page| page.id.as_str())
        .collect();
    assert_eq!(
        page_ids,
        vec![
            "overview",
            "components",
            "software",
            "relationships",
            "changes",
            "asset"
        ]
    );
    let capability_ids: Vec<&str> = descriptor
        .capabilities
        .iter()
        .map(|capability| capability.id.as_str())
        .collect();
    assert_eq!(
        capability_ids,
        vec!["hardware.inventory", CAP_ASSET, CAP_SNAPSHOT]
    );

    let probe = fixture.module.probe().expect("probe");
    assert_eq!(probe.observed["cis"][0]["id"], "system:host");
    assert_eq!(probe.persistent["asset_tag"], "");
    for page in [
        "overview",
        "components",
        "software",
        "relationships",
        "changes",
        "asset",
    ] {
        let view = fixture
            .module
            .view(&probe.persistent, page)
            .unwrap_or_else(|error| panic!("{page}: {}", error.message));
        assert!(
            view.title
                .as_deref()
                .is_some_and(|title| title.starts_with("CMDB > "))
        );
    }
    let components = fixture
        .module
        .view(&probe.persistent, "components")
        .expect("components");
    assert!(find_node(&components.nodes, "components_devices_table").is_some());
    let software = fixture
        .module
        .view(&probe.persistent, "software")
        .expect("software");
    assert!(find_node(&software.nodes, "software_drivers_table").is_some());
    let asset = fixture
        .module
        .view(&probe.persistent, "asset")
        .expect("asset");
    assert!(find_node(&asset.nodes, "asset_asset_tag").is_some());
    assert!(find_node(&asset.nodes, "asset_apply").is_some());

    let mut draft = probe.persistent.clone();
    let query = fixture
        .module
        .invoke(&mut draft, "hardware.inventory", &json!({}))
        .expect("query");
    assert!(query.result.is_some());
    let error = fixture
        .module
        .invoke(&mut draft, "hardware.configure", &json!({}))
        .expect_err("driver mutation unsupported");
    assert_eq!(error.code, ErrorCode::Unsupported);
    let error = fixture
        .module
        .invoke(&mut draft, "hardware.unknown", &json!({}))
        .expect_err("unknown capability");
    assert_eq!(error.code, ErrorCode::Unavailable);
}

#[test]
fn asset_metadata_edit_validates_plans_applies_and_rolls_back() {
    let mut fixture = Fixture::new("asset");
    let probe = fixture.module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    fixture
        .module
        .invoke(
            &mut draft,
            CAP_ASSET,
            &json!({"asset_tag": " RAVEN-0042 ", "owner": "Operations", "support_until": "2027-06-30"}),
        )
        .expect("stage asset");
    assert_eq!(draft["asset_tag"], " RAVEN-0042 ");
    assert!(fixture.module.validate(&draft).expect("validate").valid);
    let view = fixture.module.view(&draft, "asset").expect("asset view");
    assert_eq!(
        find_node(&view.nodes, "asset_asset_tag")
            .and_then(|node| node.value.as_ref())
            .and_then(Value::as_str),
        Some("RAVEN-0042")
    );

    let plan = fixture.module.plan(&probe, &draft).expect("plan asset");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].step_id, "hardware.asset");
    assert_eq!(plan.steps[0].resources, vec!["file:/etc/raven/cmdb.toml"]);
    assert!(
        plan.diff
            .iter()
            .any(|entry| entry.field.as_deref() == Some("asset_tag"))
    );

    let prepared = fixture
        .module
        .prepare(&draft, &plan.steps)
        .expect("prepare");
    fixture
        .module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply");
    let saved = fixture.store.read_asset().expect("saved asset");
    assert_eq!(
        saved,
        AssetMetadata {
            asset_tag: "RAVEN-0042".to_owned(),
            owner: "Operations".to_owned(),
            support_until: "2027-06-30".to_owned(),
            ..AssetMetadata::default()
        }
    );
    assert!(fixture.root().join("etc/raven/cmdb.toml").is_file());
    assert!(
        !fixture
            .root()
            .join("var/db/raven/cmdb-history.json")
            .exists()
    );

    let probe_after = fixture.module.probe().expect("probe after");
    assert_eq!(probe_after.persistent["asset_tag"], "RAVEN-0042");

    fixture.module.compensate(&prepared).expect("compensate");
    assert!(!fixture.root().join("etc/raven/cmdb.toml").exists());
    let probe_restored = fixture.module.probe().expect("probe restored");
    assert_eq!(probe_restored.persistent["asset_tag"], "");

    let mut invalid = probe.persistent.clone();
    fixture
        .module
        .invoke(
            &mut invalid,
            CAP_ASSET,
            &json!({"support_until": "2026-02-30", "owner": "bad\nvalue"}),
        )
        .expect("stage invalid");
    let validation = fixture.module.validate(&invalid).expect("validate invalid");
    assert!(!validation.valid);
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.path.as_deref() == Some("support_until"))
    );
    assert!(
        validation
            .errors
            .iter()
            .any(|issue| issue.path.as_deref() == Some("owner"))
    );
    let error = fixture
        .module
        .plan(&probe, &invalid)
        .expect_err("invalid plan");
    assert_eq!(error.code, ErrorCode::Validation);

    let error = fixture
        .module
        .invoke(&mut draft, CAP_ASSET, &json!({"serial": "x"}))
        .expect_err("unknown field");
    assert_eq!(error.code, ErrorCode::Validation);
    let error = fixture
        .module
        .invoke(&mut draft, CAP_ASSET, &json!({"owner": 3}))
        .expect_err("wrong type");
    assert_eq!(error.code, ErrorCode::Validation);
}

#[test]
fn snapshot_records_baseline_and_change_history() {
    let mut fixture = Fixture::new("snapshot");
    let probe = fixture.module.probe().expect("probe");
    let mut draft = probe.persistent.clone();
    fixture
        .module
        .invoke(&mut draft, CAP_SNAPSHOT, &json!({}))
        .expect("request snapshot");
    assert_eq!(draft["snapshot_requested"], true);
    let plan = fixture.module.plan(&probe, &draft).expect("snapshot plan");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].step_id, "hardware.snapshot");
    let prepared = fixture
        .module
        .prepare(&draft, &plan.steps)
        .expect("prepare");
    fixture
        .module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply snapshot");
    let history = fixture.store.read_history().expect("history");
    assert_eq!(history.entries.len(), 1);
    assert!(history.baseline.is_some());

    let changes = fixture
        .module
        .view(&probe.persistent, "changes")
        .expect("changes view");
    let history_table = find_node(&changes.nodes, "changes_history_table")
        .and_then(|node| node.value.as_ref())
        .map(Value::to_string)
        .expect("history table");
    assert!(history_table.contains("Baseline recorded"));

    fixture.set_serial("serial-b");
    let probe_changed = fixture.module.probe().expect("probe changed");
    assert!(probe_changed.revision != probe.revision);
    let changes = fixture
        .module
        .view(&probe_changed.persistent, "changes")
        .expect("pending view");
    let pending = find_node(&changes.nodes, "changes_pending_table")
        .and_then(|node| node.value.as_ref())
        .map(Value::to_string)
        .expect("pending table");
    assert!(pending.contains("Serial number"));
    assert!(pending.contains("serial-a"));
    assert!(pending.contains("serial-b"));

    let mut draft = probe_changed.persistent.clone();
    fixture
        .module
        .invoke(&mut draft, CAP_SNAPSHOT, &json!({}))
        .expect("request second snapshot");
    let plan = fixture
        .module
        .plan(&probe_changed, &draft)
        .expect("second plan");
    let prepared = fixture
        .module
        .prepare(&draft, &plan.steps)
        .expect("prepare second");
    fixture
        .module
        .apply(&draft, &plan.steps, &prepared)
        .expect("apply second");
    let history = fixture.store.read_history().expect("history second");
    assert_eq!(history.entries.len(), 2);
    assert_eq!(history.entries[1].changes.len(), 1);
    assert!(history.entries[1].changes[0].summary().contains("serial-b"));
    let pending_after = fixture.module.probe().expect("probe after snapshot");
    let view = fixture
        .module
        .view(&pending_after.persistent, "changes")
        .expect("changes after");
    assert!(find_node(&view.nodes, "changes_pending_empty").is_some());

    fixture
        .module
        .compensate(&prepared)
        .expect("rollback second snapshot");
    let rolled_back = fixture.store.read_history().expect("rolled back history");
    assert_eq!(rolled_back.entries.len(), 1);
    assert!(
        rolled_back
            .baseline
            .expect("baseline")
            .cis
            .iter()
            .find(|ci| ci.id == "board:main")
            .and_then(|ci| ci.attr("Serial number"))
            == Some("serial-a")
    );
}

#[test]
fn backend_error_propagates_for_probe_and_inventory() {
    let root = TempRoot::new("failure");
    let backend = TestBackend {
        inventory: Arc::new(Mutex::new(sample_inventory())),
        store: CmdbStore::at(root.path()),
        fail: true,
    };
    let mut module = HardwareModule::new(backend);
    assert_eq!(
        module.probe().expect_err("failure").code,
        ErrorCode::Unavailable
    );
    let error = module
        .invoke(&mut json!({}), "hardware.inventory", &json!({}))
        .expect_err("failure");
    assert_eq!(error.code, ErrorCode::Unavailable);
}
