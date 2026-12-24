// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use serde_json::json;

use super::{JournalRecord, OperationJournal, TransactionJournal};
use crate::operation::{OperationProgress, OperationState};
use crate::transaction::{TransactionSemantics, TransactionState};

fn transaction(state: TransactionState, updated_at: u64) -> JournalRecord {
    JournalRecord::Transaction(TransactionJournal {
        id: "t-1".to_owned(),
        state,
        classes: vec!["appearance".to_owned()],
        module_ids: vec!["raven-module-appearance".to_owned()],
        principal: "bo".to_owned(),
        agent: false,
        session: Some("s-1".to_owned()),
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
fn records_round_trip_and_report_retention_policy() {
    let record = transaction(TransactionState::Committed, 100);
    let encoded = serde_json::to_value(&record).expect("serialize");
    let decoded: JournalRecord = serde_json::from_value(encoded).expect("deserialize");
    assert_eq!(decoded, record);
    assert_eq!(decoded.id(), "t-1");
    assert_eq!(decoded.kind(), "transaction");
    assert!(decoded.removable_at(200));
    assert!(!decoded.removable_at(50));
    assert!(!transaction(TransactionState::RecoveryRequired, 100).removable_at(1000));
    assert!(!transaction(TransactionState::TerminalFailed, 100).removable_at(1000));
    assert!(!transaction(TransactionState::AwaitingConfirmation, 100).removable_at(1000));

    let operation = JournalRecord::Operation(OperationJournal {
        id: "op-1".to_owned(),
        kind: "scan".to_owned(),
        owner: "s-1".to_owned(),
        principal: "bo".to_owned(),
        agent: false,
        transaction_id: None,
        state: OperationState::Succeeded,
        phase: "done".to_owned(),
        progress: OperationProgress {
            done: 2,
            total: 2,
            unit: "items".to_owned(),
            message: None,
        },
        cancellable: false,
        cancellable_phases: Vec::new(),
        cancellation_phase: None,
        result: Some(json!({"ok": true})),
        error: None,
        sequence: 3,
        created_at: 1,
        updated_at: 2,
    });
    assert!(operation.removable_at(10));
}
