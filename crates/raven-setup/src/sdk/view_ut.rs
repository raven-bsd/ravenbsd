// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use crate::sdk::view::{
    ViewBuilder, action_node, section_node, text_node, validate_view, view_node,
};
use crate::session::{AccessibilityMetadata, View, ViewNodeKind};
use crate::wire::ErrorCode;

#[test]
fn view_builder_constructs_and_validates_nested_views() {
    let text = text_node("hostname", "Hostname", json!("raven")).expect("text");
    let action = action_node(
        "apply",
        "Apply",
        "interfaces.address",
        Some(json!({"interface": "eth0"})),
    )
    .expect("action");
    let section = section_node("addressing", "Addressing", vec![text, action]).expect("section");
    let view = ViewBuilder::new("Interfaces")
        .push(section)
        .expect("push")
        .build();
    assert_eq!(view.title.as_deref(), Some("Interfaces"));
    assert_eq!(view.nodes.len(), 1);
    validate_view(&view).expect("valid view");
    let value = serde_json::to_value(&view).expect("serialize");
    let parsed: View = serde_json::from_value(value).expect("deserialize");
    assert_eq!(parsed, view);
}

#[test]
fn duplicate_ids_and_invalid_ids_are_rejected() {
    let error = view_node("bad id", ViewNodeKind::Text).expect_err("bad id");
    assert_eq!(error.code, ErrorCode::Usage);

    let first = text_node("hostname", "Hostname", json!("raven")).expect("first");
    let second = text_node("hostname", "Other", json!("raven2")).expect("second");
    let error = ViewBuilder::new("Interfaces")
        .push(first)
        .expect("push first")
        .push(second)
        .expect_err("duplicate id");
    assert_eq!(error.code, ErrorCode::Conflict);

    let child1 = text_node("mode", "Mode", json!("dhcp")).expect("child");
    let child2 = text_node("mode", "Mode", json!("static")).expect("duplicate");
    let error = section_node("addressing", "Addressing", vec![child1, child2])
        .expect_err("duplicate child");
    assert_eq!(error.code, ErrorCode::Conflict);
}

#[test]
fn invalid_action_required_features_and_fallback_are_rejected() {
    let action = view_node("apply", ViewNodeKind::Action).expect("action");
    let view = View {
        title: None,
        nodes: vec![action],
    };
    assert_eq!(
        validate_view(&view)
            .expect_err("missing action binding")
            .code,
        ErrorCode::Usage
    );

    let mut node = text_node("hostname", "Hostname", json!("raven")).expect("node");
    node.required = Some(vec![String::new()]);
    let view = View {
        title: None,
        nodes: vec![node],
    };
    assert_eq!(
        validate_view(&view)
            .expect_err("empty required feature")
            .code,
        ErrorCode::Usage
    );

    let mut node = text_node("hostname", "Hostname", json!("raven")).expect("node");
    node.fallback = Some(Box::new(
        text_node("hostname", "Hostname fallback", json!("raven")).expect("fallback"),
    ));
    let view = View {
        title: None,
        nodes: vec![node],
    };
    assert_eq!(
        validate_view(&view)
            .expect_err("fallback duplicate id")
            .code,
        ErrorCode::Conflict
    );

    let mut node = text_node("hostname", "Hostname", json!("raven")).expect("node");
    node.accessibility = Some(AccessibilityMetadata {
        label: Some("Hostname".to_owned()),
        description: None,
        role: None,
    });
    let view = View {
        title: None,
        nodes: vec![node],
    };
    validate_view(&view).expect("accessibility metadata");
}
