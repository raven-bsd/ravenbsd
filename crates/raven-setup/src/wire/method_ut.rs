// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::Method;

#[test]
fn every_method_round_trips_with_its_wire_name() {
    let methods = [
        (Method::Hello, "hello"),
        (Method::Catalog, "catalog"),
        (Method::Describe, "describe"),
        (Method::Schema, "schema"),
        (Method::Activate, "activate"),
        (Method::Deactivate, "deactivate"),
        (Method::Health, "health"),
        (Method::Subscribe, "subscribe"),
        (Method::OpenSession, "open_session"),
        (Method::CloseSession, "close_session"),
        (Method::Probe, "probe"),
        (Method::View, "view"),
        (Method::Invoke, "invoke"),
        (Method::Validate, "validate"),
        (Method::Plan, "plan"),
        (Method::Refresh, "refresh"),
        (Method::Apply, "apply"),
        (Method::TransactionGet, "transaction_get"),
        (Method::TransactionList, "transaction_list"),
        (Method::Confirm, "confirm"),
        (Method::Rollback, "rollback"),
        (Method::OperationGet, "operation_get"),
        (Method::OperationList, "operation_list"),
        (Method::OperationCancel, "operation_cancel"),
    ];
    for (method, wire) in methods {
        assert_eq!(method.as_str(), wire);
        assert_eq!(method.to_string(), wire);
        assert_eq!(
            serde_json::to_value(method).expect("serialize"),
            json!(wire)
        );
        let parsed: Method = serde_json::from_value(json!(wire)).expect("deserialize");
        assert_eq!(parsed, method);
    }
}
