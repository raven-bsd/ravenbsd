// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{InvokeParams, InvokeResult};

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
    let params = InvokeParams {
        session: "s-7".to_owned(),
        capability: "interfaces.address".to_owned(),
        arguments: json!({"interface": "eth0", "mode": "dhcp"}),
    };
    assert_eq!(
        serde_json::to_value(&params).expect("params"),
        json!({
            "session": "s-7",
            "capability": "interfaces.address",
            "arguments": {"interface": "eth0", "mode": "dhcp"}
        })
    );
}
