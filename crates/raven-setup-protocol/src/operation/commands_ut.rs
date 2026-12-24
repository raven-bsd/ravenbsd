// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{
    OperationCancelParams, OperationCancelResult, OperationGetParams, OperationListParams,
    OperationListResult,
};
use crate::operation::OperationState;

#[test]
fn operation_command_messages_round_trip() {
    let get = OperationGetParams {
        operation_id: "op-1".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&get).expect("get"),
        json!({"operation_id": "op-1"})
    );
    let list = OperationListParams {
        owner: Some("s-7".to_owned()),
    };
    let value = serde_json::to_value(&list).expect("list");
    assert_eq!(
        serde_json::from_value::<OperationListParams>(value).expect("parse list"),
        list
    );
    let empty = OperationListResult {
        operations: Vec::new(),
    };
    assert_eq!(
        serde_json::from_value::<OperationListResult>(
            serde_json::to_value(&empty).expect("list result")
        )
        .expect("parse list result"),
        empty
    );
    let cancel = OperationCancelParams {
        operation_id: "op-1".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&cancel).expect("cancel"),
        json!({"operation_id": "op-1"})
    );
    let result = OperationCancelResult {
        operation_id: "op-1".to_owned(),
        state: OperationState::Cancelling,
        cancellation_phase: Some("stopping".to_owned()),
    };
    assert_eq!(
        serde_json::from_value::<OperationCancelResult>(
            serde_json::to_value(&result).expect("cancel result")
        )
        .expect("parse cancel result"),
        result
    );
}
