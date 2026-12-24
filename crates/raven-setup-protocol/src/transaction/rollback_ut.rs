// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{RollbackParams, RollbackResult};
use crate::transaction::TransactionState;

#[test]
fn rollback_messages_round_trip() {
    let params = RollbackParams {
        transaction_id: "t-8".to_owned(),
        token: "r-8".to_owned(),
    };
    let value = serde_json::to_value(&params).expect("serialize params");
    assert_eq!(
        serde_json::from_value::<RollbackParams>(value).expect("parse params"),
        params
    );
    let result = RollbackResult {
        id: "t-9".to_owned(),
        state: TransactionState::Compensating,
    };
    let value = serde_json::to_value(&result).expect("serialize result");
    assert_eq!(
        serde_json::from_value::<RollbackResult>(value).expect("parse result"),
        result
    );
}
