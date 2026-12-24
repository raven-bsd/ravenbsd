// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{ApplyParams, ApplyResult};
use crate::transaction::{RollbackInfo, TransactionSemantics, TransactionState};

#[test]
fn apply_messages_round_trip() {
    let params = ApplyParams {
        session: "s-7".to_owned(),
        plan_id: "p-8".to_owned(),
        base_revision: "rev-opaque-14".to_owned(),
        draft_revision: "draft-opaque-2".to_owned(),
        approval: Some(json!({"approved_by": "bo"})),
    };
    let value = serde_json::to_value(&params).expect("serialize params");
    assert_eq!(
        serde_json::from_value::<ApplyParams>(value).expect("parse params"),
        params
    );
    let result = ApplyResult {
        transaction_id: "t-8".to_owned(),
        state: TransactionState::AwaitingConfirmation,
        deadline: Some("2026-12-24T14:05:00Z".to_owned()),
        rollback: Some(RollbackInfo {
            available: true,
            token: Some("r-8".to_owned()),
            semantics: TransactionSemantics::Compensating,
        }),
        summary: Some("interfaces.eth0.mode".to_owned()),
    };
    let value = serde_json::to_value(&result).expect("serialize result");
    assert_eq!(
        serde_json::from_value::<ApplyResult>(value).expect("parse result"),
        result
    );
}
