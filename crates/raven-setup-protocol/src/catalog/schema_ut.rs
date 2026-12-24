// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{CapabilityAction, SchemaParams, SchemaResult};
use crate::catalog::{CapabilityKind, ConfirmedCommitDescriptor};
use crate::transaction::TransactionSemantics;

#[test]
fn schema_messages_round_trip() {
    let params = SchemaParams {
        capability: "interfaces.address".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&params).expect("params"),
        json!({"capability": "interfaces.address"})
    );
    let result = SchemaResult {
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
    };
    let value = serde_json::to_value(&result).expect("serialize");
    let parsed: SchemaResult = serde_json::from_value(value).expect("deserialize");
    assert_eq!(parsed, result);
}
