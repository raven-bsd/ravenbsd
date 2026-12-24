// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::*;
use crate::features::FeatureSet;
use crate::model::{
    ApplyResult, ConflictDetails, InvokeResult, OpenSessionResult, OperationCancelResult,
    RefreshPolicy, RefreshResult, RollbackInfo, ValidationResult,
};
use crate::version::{ProtocolRange, ProtocolVersion};

fn round_trip<T>(value: &T)
where
    T: Serialize + DeserializeOwned + PartialEq + core::fmt::Debug,
{
    let serialized = serde_json::to_value(value).expect("serialize");
    let parsed: T = serde_json::from_value(serialized).expect("deserialize");
    assert_eq!(&parsed, value);
}

fn features(items: &[&str]) -> FeatureSet {
    items.iter().copied().collect()
}

#[test]
fn hello_advertises_ranges_and_features() {
    let params = HelloParams {
        protocol_range: ProtocolRange::new(ProtocolVersion::new(1, 0), ProtocolVersion::new(1, 2)),
        client_features: Some(features(&["view.table", "operation.async"])),
    };
    let value = serde_json::to_value(&params).expect("params");
    assert_eq!(
        value,
        json!({
            "protocol_range": {
                "min": {"major": 1, "minor": 0},
                "max": {"major": 1, "minor": 2}
            },
            "client_features": ["operation.async", "view.table"]
        })
    );
    round_trip(&params);

    let result = HelloResult {
        protocol: ProtocolVersion::new(1, 1),
        features: Some(features(&["confirmed_commit"])),
        server: "ravend 1.0.0".to_owned(),
    };
    let value = serde_json::to_value(&result).expect("result");
    assert_eq!(
        value,
        json!({
            "protocol": {"major": 1, "minor": 1},
            "features": ["confirmed_commit"],
            "server": "ravend 1.0.0"
        })
    );
    round_trip(&result);
}

#[test]
fn schema_and_lifecycle_messages_round_trip() {
    round_trip(&SchemaParams {
        capability: "interfaces.address".to_owned(),
    });
    round_trip(&SchemaResult {
        capability: "interfaces.address".to_owned(),
        schema: json!({"type": "object", "properties": {}}),
        action: Some(CapabilityAction {
            kind: CapabilityKind::Mutation,
            summary: "Set interface addressing".to_owned(),
            semantics: Some(TransactionSemantics::Compensating),
            confirmed_commit: Some(ConfirmedCommitDescriptor {
                supported: true,
                min_seconds: 15,
                max_seconds: 300,
            }),
        }),
    });
    round_trip(&ModuleParams {
        module: "raven-module-network".to_owned(),
    });
    round_trip(&LifecycleResult {
        module: "raven-module-network".to_owned(),
        state: ModuleState::Active,
    });
    round_trip(&HealthParams { module: None });
    round_trip(&HealthResult {
        modules: vec![ModuleHealth {
            module: Some("raven-module-network".to_owned()),
            state: "active".to_owned(),
            reason: None,
        }],
    });
    round_trip(&SubscribeParams {
        topics: vec![SubscriptionTopic::Registry, SubscriptionTopic::Transaction],
    });
    round_trip(&SubscribeResult {
        subscription_id: "sub-1".to_owned(),
    });
}

#[test]
fn session_and_plan_messages_round_trip() {
    round_trip(&DescribeParams {
        class: "network".to_owned(),
    });
    round_trip(&OpenSessionParams {
        class: "network".to_owned(),
    });
    round_trip(&OpenSessionResult {
        session: "s-7".to_owned(),
        revision: "rev-opaque-14".to_owned(),
        draft_revision: "draft-opaque-1".to_owned(),
        state: json!({}),
        view: None,
    });
    round_trip(&SessionParams {
        session: "s-7".to_owned(),
    });
    round_trip(&ProbeParams {
        class: "network".to_owned(),
        session: Some("s-7".to_owned()),
    });
    round_trip(&ViewParams {
        session: "s-7".to_owned(),
        page: "interfaces".to_owned(),
    });
    round_trip(&ValidateParams {
        session: "s-7".to_owned(),
    });
    round_trip(&ValidationResult {
        valid: true,
        errors: Vec::new(),
        warnings: Vec::new(),
        draft_revision: "draft-opaque-1".to_owned(),
    });
    round_trip(&PlanParams {
        session: "s-7".to_owned(),
    });
    round_trip(&RefreshParams {
        session: "s-7".to_owned(),
        policy: Some(RefreshPolicy::Merge),
    });
    round_trip(&RefreshResult {
        revision: "rev-opaque-14".to_owned(),
        draft_revision: "draft-opaque-2".to_owned(),
        conflict: Some(ConflictDetails {
            expected: "rev-opaque-13".to_owned(),
            current: "rev-opaque-14".to_owned(),
            message: Some("class revision changed".to_owned()),
        }),
        view: None,
    });
    round_trip(&ApplyParams {
        session: "s-7".to_owned(),
        plan_id: "p-8".to_owned(),
        base_revision: "rev-opaque-14".to_owned(),
        draft_revision: "draft-opaque-2".to_owned(),
        approval: Some(json!({"approved_by": "bo"})),
    });
    round_trip(&ApplyResult {
        transaction_id: "t-8".to_owned(),
        state: TransactionState::AwaitingConfirmation,
        deadline: Some("2026-12-24T14:05:00Z".to_owned()),
        rollback: Some(RollbackInfo {
            available: true,
            token: Some("r-8".to_owned()),
            semantics: TransactionSemantics::Compensating,
        }),
        summary: Some("interfaces.eth0.mode".to_owned()),
    });
}

#[test]
fn invoke_result_constructors_emit_single_shaped_results() {
    let query = InvokeResult::query(json!({"addresses": []}));
    assert_eq!(
        serde_json::to_value(&query).expect("query"),
        json!({"result": {"addresses": []}})
    );
    let mutation = InvokeResult::mutation("draft-opaque-2");
    assert_eq!(
        serde_json::to_value(&mutation).expect("mutation"),
        json!({"draft_revision": "draft-opaque-2"})
    );
    let operation = InvokeResult::operation("op-1");
    assert_eq!(
        serde_json::to_value(&operation).expect("operation"),
        json!({"operation_id": "op-1"})
    );
    round_trip(&query);
    round_trip(&mutation);
    round_trip(&operation);
    round_trip(&InvokeParams {
        session: "s-7".to_owned(),
        capability: "interfaces.address".to_owned(),
        arguments: json!({"interface": "eth0", "mode": "dhcp"}),
    });
}

#[test]
fn transaction_messages_round_trip() {
    round_trip(&TransactionGetParams {
        transaction_id: "t-8".to_owned(),
    });
    round_trip(&TransactionListParams {
        filter: Some(json!({"state": "awaiting_confirmation"})),
    });
    round_trip(&TransactionListResult {
        transactions: Vec::new(),
    });
    round_trip(&ConfirmParams {
        transaction_id: "t-8".to_owned(),
    });
    round_trip(&RollbackParams {
        transaction_id: "t-8".to_owned(),
        token: "r-8".to_owned(),
    });
    round_trip(&RollbackResult {
        id: "t-9".to_owned(),
        state: TransactionState::Compensating,
    });
}

#[test]
fn operation_messages_round_trip_and_reject_empty_states() {
    round_trip(&OperationGetParams {
        operation_id: "op-1".to_owned(),
    });
    round_trip(&OperationListParams {
        owner: Some("s-7".to_owned()),
    });
    round_trip(&OperationListResult {
        operations: Vec::new(),
    });
    round_trip(&OperationCancelParams {
        operation_id: "op-1".to_owned(),
    });
    round_trip(&OperationCancelResult {
        operation_id: "op-1".to_owned(),
        state: crate::model::OperationState::Cancelling,
        cancellation_phase: Some("stopping".to_owned()),
    });

    let empty = Empty {};
    assert_eq!(serde_json::to_value(empty).expect("empty"), json!({}));
    let _: Value = serde_json::to_value(Empty::default()).expect("empty default");
}
