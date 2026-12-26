// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{CapabilityKind, ClassDescriptor, CliCommandDescriptor, DescribeParams};
use crate::transaction::TransactionSemantics;

#[test]
fn class_descriptor_matches_the_golden_describe_model() {
    let golden = json!({
        "id": "network",
        "category": "network",
        "navigation": {"category_title": "Network", "order": 20},
        "title": "Network",
        "module": "raven-module-network",
        "version": "1.0.0",
        "configuration": {
            "state_model": ["observed", "running", "persistent", "candidate"],
            "supports_confirmed_commit": true
        },
        "pages": [
            {"id": "interfaces", "title": "Interfaces", "order": 10},
            {"id": "wifi", "title": "Wi-Fi", "order": 20},
            {"id": "dns", "title": "DNS", "order": 30},
            {"id": "routing", "title": "Routing", "order": 40},
            {"id": "mptcp", "title": "MPTCP", "order": 50}
        ],
        "capabilities": [{
            "id": "interfaces.address",
            "kind": "mutation",
            "summary": "Set interface addressing",
            "schema": {"type": "object", "properties": {}},
            "semantics": "compensating",
            "confirmed_commit": {"supported": true, "min_seconds": 15, "max_seconds": 300}
        }]
    });
    let descriptor: ClassDescriptor = serde_json::from_value(golden.clone()).expect("descriptor");
    assert_eq!(descriptor.pages.len(), 5);
    assert_eq!(descriptor.capabilities[0].kind, CapabilityKind::Mutation);
    assert_eq!(
        descriptor.capabilities[0].semantics,
        Some(TransactionSemantics::Compensating)
    );
    assert_eq!(descriptor.configuration.state_model.len(), 4);
    assert_eq!(
        serde_json::to_value(&descriptor).expect("serialize"),
        golden
    );
    let params = DescribeParams {
        class: "network".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&params).expect("serialize"),
        json!({"class": "network"})
    );
}

#[test]
fn cli_commands_are_optional_and_round_trip_when_present() {
    let golden = json!({
        "id": "services",
        "category": "system",
        "navigation": {"category_title": "System", "order": 30},
        "title": "Services",
        "module": "raven-module-services",
        "version": "1.0.0",
        "configuration": {
            "state_model": ["observed", "persistent"],
            "supports_confirmed_commit": false
        },
        "pages": [],
        "capabilities": [{
            "id": "services.status",
            "kind": "query",
            "summary": "Show one service",
            "schema": {"type": "object", "properties": {"name": {"type": "string"}}}
        }],
        "cli_commands": [{
            "name": "status",
            "capability": "services.status",
            "positional": ["name"]
        }]
    });
    let descriptor: ClassDescriptor = serde_json::from_value(golden.clone()).expect("descriptor");
    assert_eq!(
        descriptor.cli_commands,
        vec![CliCommandDescriptor::new("status", "services.status").positional(["name"])]
    );
    assert_eq!(
        serde_json::to_value(&descriptor).expect("serialize"),
        golden
    );
}
