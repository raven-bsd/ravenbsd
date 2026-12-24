// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{OperationProgress, OperationState, OperationStatus};

#[test]
fn operation_status_round_trips() {
    let operation = OperationStatus {
        id: "op-1".to_owned(),
        kind: "storage.discover".to_owned(),
        owner: "s-7".to_owned(),
        transaction_id: None,
        state: OperationState::Running,
        progress: OperationProgress {
            done: 2,
            total: 5,
            unit: "devices".to_owned(),
            message: Some("scanning".to_owned()),
        },
        cancellable: false,
        cancellable_phases: vec!["applying".to_owned()],
        result: None,
        error: None,
        created: "2026-12-24T14:00:00Z".to_owned(),
        updated: "2026-12-24T14:00:01Z".to_owned(),
    };
    let value = serde_json::to_value(&operation).expect("serialize");
    let parsed: OperationStatus = serde_json::from_value(value).expect("deserialize");
    assert_eq!(parsed, operation);
}
