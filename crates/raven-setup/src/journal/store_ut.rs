// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::JournalStore;
use crate::journal::{JournalRecord, TransactionJournal};
use crate::transaction::{TransactionSemantics, TransactionState};
use crate::wire::ErrorCode;

fn scratch(name: &str) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("raven-setup-journal-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn transaction(id: &str, state: TransactionState, updated_at: u64) -> JournalRecord {
    JournalRecord::Transaction(TransactionJournal {
        id: id.to_owned(),
        state,
        classes: vec!["appearance".to_owned()],
        module_ids: vec!["raven-module-appearance".to_owned()],
        principal: "bo".to_owned(),
        agent: false,
        session: None,
        base_revisions: BTreeMap::new(),
        draft_revision: None,
        plan_id: None,
        plan_hash: "hash".to_owned(),
        steps: Vec::new(),
        step_statuses: Vec::new(),
        semantics: TransactionSemantics::Compensating,
        confirmation_deadline: None,
        confirmation_seconds: None,
        prepared: BTreeMap::new(),
        rollback: None,
        new_revision: None,
        report: None,
        error: None,
        recovery_marker: false,
        created_at: updated_at,
        updated_at,
    })
}

#[test]
fn put_reopen_round_trip_and_private_permissions() {
    let root = scratch("roundtrip");
    let mut store = JournalStore::open(&root).expect("open");
    store
        .put(transaction("t-1", TransactionState::Committed, 10))
        .expect("put");
    assert_eq!(store.sequence(), 1);
    let file = root.join("t-1.json");
    assert!(file.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&root).expect("meta").permissions().mode() & 0o777,
            0o700
        );
    }
    drop(store);
    let reopened = JournalStore::open(&root).expect("reopen");
    assert_eq!(
        reopened.get("t-1"),
        Some(&transaction("t-1", TransactionState::Committed, 10))
    );
    assert_eq!(reopened.sequence(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn corrupted_checksum_fails_closed() {
    let root = scratch("corrupt");
    let mut store = JournalStore::open(&root).expect("open");
    store
        .put(transaction("t-1", TransactionState::Committed, 10))
        .expect("put");
    drop(store);
    let file = root.join("t-1.json");
    let text = std::fs::read_to_string(&file).expect("read");
    let corrupted = text.replace("\"committed\"", "\"failed\"");
    std::fs::write(&file, corrupted).expect("corrupt");
    let error = JournalStore::open(&root).expect_err("checksum");
    assert_eq!(error.code, ErrorCode::Journal);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn retention_removes_terminal_records_but_keeps_recovery_records() {
    let root = scratch("retention");
    let mut store = JournalStore::open(&root).expect("open");
    store
        .put(transaction("done", TransactionState::Committed, 10))
        .expect("done");
    store
        .put(transaction(
            "recovery",
            TransactionState::RecoveryRequired,
            10,
        ))
        .expect("recovery");
    store
        .put(transaction(
            "terminal",
            TransactionState::TerminalFailed,
            10,
        ))
        .expect("terminal");
    store
        .put(transaction("recent", TransactionState::Committed, 500))
        .expect("recent");
    assert_eq!(store.cleanup_terminal(100).expect("cleanup"), 1);
    assert!(store.get("done").is_none());
    assert!(store.get("recovery").is_some());
    assert!(store.get("terminal").is_some());
    assert!(store.get("recent").is_some());
    let _ = std::fs::remove_dir_all(&root);
}
