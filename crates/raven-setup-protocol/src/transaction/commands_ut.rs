// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{ConfirmParams, TransactionGetParams, TransactionListParams, TransactionListResult};

#[test]
fn transaction_command_messages_round_trip() {
    let get = TransactionGetParams {
        transaction_id: "t-8".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&get).expect("get"),
        json!({"transaction_id": "t-8"})
    );
    let list = TransactionListParams {
        filter: Some(json!({"state": "awaiting_confirmation"})),
    };
    let value = serde_json::to_value(&list).expect("list");
    assert_eq!(
        serde_json::from_value::<TransactionListParams>(value).expect("parse list"),
        list
    );
    let empty = TransactionListResult {
        transactions: Vec::new(),
    };
    assert_eq!(
        serde_json::from_value::<TransactionListResult>(
            serde_json::to_value(&empty).expect("list result")
        )
        .expect("parse list result"),
        empty
    );
    let confirm = ConfirmParams {
        transaction_id: "t-8".to_owned(),
    };
    assert_eq!(
        serde_json::from_value::<ConfirmParams>(serde_json::to_value(&confirm).expect("confirm"))
            .expect("parse confirm"),
        confirm
    );
}
