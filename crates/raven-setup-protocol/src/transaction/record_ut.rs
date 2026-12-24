// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::*;

#[test]
fn transactions_round_trip() {
    let step = TransactionStep {
        step_id: "step-1".to_owned(),
        owner: "network".to_owned(),
        target: "eth0".to_owned(),
        semantics: TransactionSemantics::Compensating,
        status: StepStatus::Applied,
        message: None,
    };
    let rollback = RollbackInfo {
        available: true,
        token: Some("r-8".to_owned()),
        semantics: TransactionSemantics::Compensating,
    };
    let report = TransactionReport {
        applied: true,
        state: TransactionState::AwaitingConfirmation,
        revision: Some("rev-opaque-15".to_owned()),
        steps: vec![step.clone()],
        rollback: Some(rollback.clone()),
        recovery: Some(RecoveryStatus {
            required: false,
            message: None,
        }),
    };
    let summary = TransactionSummary {
        transaction_id: "t-8".to_owned(),
        state: TransactionState::AwaitingConfirmation,
        classes: vec!["network".to_owned()],
        principal: "bo".to_owned(),
        session: Some("s-7".to_owned()),
        base_revision: Some("rev-opaque-14".to_owned()),
        new_revision: Some("rev-opaque-15".to_owned()),
        steps: vec![step],
        semantics: TransactionSemantics::Compensating,
        confirmation_deadline: Some("2026-12-24T14:05:00Z".to_owned()),
        result: Some(report),
        rollback: Some(rollback),
        recovery: None,
    };
    let value = serde_json::to_value(&summary).expect("serialize");
    let parsed: TransactionSummary = serde_json::from_value(value).expect("deserialize");
    assert_eq!(parsed, summary);
}

#[test]
fn semantics_weakest_is_the_weakest_step_guarantee() {
    assert_eq!(
        TransactionSemantics::Atomic.weakest(TransactionSemantics::Atomic),
        TransactionSemantics::Atomic
    );
    assert_eq!(
        TransactionSemantics::Atomic.weakest(TransactionSemantics::Compensating),
        TransactionSemantics::Compensating
    );
    assert_eq!(
        TransactionSemantics::Compensating.weakest(TransactionSemantics::Irreversible),
        TransactionSemantics::Irreversible
    );
    assert_eq!(
        TransactionSemantics::Irreversible.weakest(TransactionSemantics::Atomic),
        TransactionSemantics::Irreversible
    );
    assert_eq!(
        serde_json::to_value(TransactionSemantics::Irreversible).expect("semantics"),
        json!("irreversible")
    );
}
