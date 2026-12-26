// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;

use super::{CmdbStore, HISTORY_VERSION};
use crate::asset::AssetMetadata;
use crate::model::{Ci, CmdbHistory, CmdbInventory};
use raven_setup::wire::ErrorCode;

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

fn temp_root(tag: &str) -> std::path::PathBuf {
    let unique = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "raven-cmdb-store-{tag}-{}-{unique}",
        std::process::id()
    ))
}

fn inventory(serial: &str) -> CmdbInventory {
    let mut inventory = CmdbInventory::new("2026-01-01T00:00:00Z");
    inventory.add_ci(
        Ci::new(
            "board:main",
            "board",
            "Raven board",
            "test",
            "2026-01-01T00:00:00Z",
        )
        .with("Serial number", serial, "test"),
    );
    inventory
}

#[test]
fn asset_file_round_trips_and_missing_file_is_empty() {
    let root = temp_root("asset");
    let store = CmdbStore::at(&root);
    assert_eq!(
        store.read_asset().expect("missing"),
        AssetMetadata::default()
    );
    let asset = AssetMetadata {
        asset_tag: "RAV-1".to_owned(),
        owner: "Ops".to_owned(),
        notes: "primary".to_owned(),
        ..AssetMetadata::default()
    };
    store.write_asset(&asset).expect("write");
    assert_eq!(store.read_asset().expect("read"), asset);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn store_snapshot_restores_missing_and_existing_files() {
    let root = temp_root("snapshot");
    let store = CmdbStore::at(&root);
    let empty = store.snapshot_files().expect("empty snapshot");
    assert_eq!(empty["asset"], serde_json::Value::Null);
    store
        .write_asset(&AssetMetadata {
            owner: "Ops".to_owned(),
            ..AssetMetadata::default()
        })
        .expect("write asset");
    let filled = store.snapshot_files().expect("filled snapshot");
    assert!(filled["asset"].is_string());
    store.restore_files(&empty).expect("restore empty");
    assert!(!store.asset_path().exists());
    assert!(!store.history_path().exists());
    store.restore_files(&filled).expect("restore filled");
    assert_eq!(store.read_asset().expect("asset").owner, "Ops");
    let error = store
        .restore_files(&json!({"asset": 5}))
        .expect_err("invalid snapshot");
    assert_eq!(error.code, ErrorCode::Rollback);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn recording_snapshots_tracks_pending_and_recorded_changes() {
    let root = temp_root("history");
    let store = CmdbStore::at(&root);
    let (diff, history) = store
        .record_snapshot(&inventory("serial-a"), "2026-01-01T00:00:00Z")
        .expect("first snapshot");
    assert!(diff.is_empty());
    assert_eq!(history.entries.len(), 1);
    assert_eq!(
        history
            .baseline
            .as_ref()
            .map(|item| item.recorded_at.as_str()),
        Some("2026-01-01T00:00:00Z")
    );
    let (pending, _) = store.pending(&inventory("serial-a")).expect("pending");
    assert!(pending.is_empty());

    let (pending, _) = store.pending(&inventory("serial-b")).expect("pending");
    assert_eq!(pending.changes.len(), 1);
    assert!(pending.changes[0].summary().contains("serial-a"));
    assert!(pending.changes[0].summary().contains("serial-b"));

    let (diff, history) = store
        .record_snapshot(&inventory("serial-b"), "2026-01-02T00:00:00Z")
        .expect("second snapshot");
    assert_eq!(diff.changes.len(), 1);
    assert_eq!(history.entries.len(), 2);
    assert_eq!(history.entries[1].changes.len(), 1);
    let reread = store.read_history().expect("reread");
    assert_eq!(reread, history);

    let (diff, history) = store
        .record_snapshot(&inventory("serial-b"), "2026-01-03T00:00:00Z")
        .expect("unchanged snapshot");
    assert!(diff.is_empty());
    assert_eq!(history.entries.len(), 2);
    assert_eq!(
        history
            .baseline
            .as_ref()
            .map(|item| item.recorded_at.as_str()),
        Some("2026-01-03T00:00:00Z")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn history_rejects_unknown_schema_versions() {
    let root = temp_root("version");
    let store = CmdbStore::at(&root);
    std::fs::create_dir_all(root.join("var/db/raven")).expect("dirs");
    let history = CmdbHistory {
        version: HISTORY_VERSION + 1,
        baseline: None,
        entries: Vec::new(),
    };
    std::fs::write(
        store.history_path(),
        serde_json::to_string(&history).expect("encode"),
    )
    .expect("write");
    let error = store.read_history().expect_err("unsupported version");
    assert_eq!(error.code, ErrorCode::Unavailable);
    assert!(error.message.contains("unsupported CMDB history version"));
    let _ = std::fs::remove_dir_all(&root);
}
