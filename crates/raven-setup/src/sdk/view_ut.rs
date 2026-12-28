// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use crate::sdk::view::{
    ViewBuilder, action_node, section_node, text_node, validate_view, view_node,
};
use crate::session::{AccessibilityMetadata, View, ViewNodeKind};
use crate::wire::ErrorCode;

#[test]
fn slider_requires_bounded_integer_metadata_and_feature() {
    let mut node = view_node("level", ViewNodeKind::Numeric).unwrap();
    node.value = Some(json!(25));
    node.extensions.insert(
        "x-setup-slider".into(),
        json!({"min":0,"max":100,"step":5,"suffix":"%"}),
    );
    let mut view = View {
        title: None,
        nodes: vec![node],
    };
    assert!(validate_view(&view).is_err());
    view.nodes[0].required = Some(vec!["view.numeric.slider".into()]);
    validate_view(&view).unwrap();
    for (field, value) in [("min", 101), ("max", 20), ("step", 0)] {
        let mut bad = view.clone();
        bad.nodes[0].extensions.get_mut("x-setup-slider").unwrap()[field] = json!(value);
        assert!(validate_view(&bad).is_err());
    }
    view.nodes[0].kind = ViewNodeKind::Text;
    assert!(validate_view(&view).is_err());
}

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

#[test]
fn dropdown_extension_requires_a_choice_with_options() {
    let mut choice = view_node("mode", ViewNodeKind::Choice).expect("choice");
    choice.value = Some(json!("dhcp"));
    choice.extensions.insert(
        crate::sdk::view::OPTIONS_EXTENSION.to_owned(),
        json!(["dhcp", "static"]),
    );
    choice
        .extensions
        .insert(crate::sdk::view::DROPDOWN_EXTENSION.to_owned(), json!(true));
    let view = View {
        title: None,
        nodes: vec![choice],
    };
    validate_view(&view).expect("valid dropdown");

    let mut missing_options = view_node("mode", ViewNodeKind::Choice).expect("choice");
    missing_options
        .extensions
        .insert(crate::sdk::view::DROPDOWN_EXTENSION.to_owned(), json!(true));
    let view = View {
        title: None,
        nodes: vec![missing_options],
    };
    assert_eq!(
        validate_view(&view).expect_err("missing options").code,
        ErrorCode::Usage
    );

    let mut wrong_kind = view_node("mode", ViewNodeKind::Text).expect("text");
    wrong_kind
        .extensions
        .insert(crate::sdk::view::OPTIONS_EXTENSION.to_owned(), json!(["a"]));
    wrong_kind
        .extensions
        .insert(crate::sdk::view::DROPDOWN_EXTENSION.to_owned(), json!(true));
    let view = View {
        title: None,
        nodes: vec![wrong_kind],
    };
    assert_eq!(
        validate_view(&view).expect_err("wrong kind").code,
        ErrorCode::Usage
    );
}

#[test]
fn choice_list_extension_requires_a_choice_with_options() {
    let mut choice = view_node("theme", ViewNodeKind::Choice).expect("choice");
    choice.value = Some(json!("ravenbsd"));
    choice.extensions.insert(
        crate::sdk::view::OPTIONS_EXTENSION.to_owned(),
        json!(["ravenbsd", "mono"]),
    );
    choice.extensions.insert(
        crate::sdk::view::CHOICE_LIST_EXTENSION.to_owned(),
        json!(true),
    );
    let view = View {
        title: None,
        nodes: vec![choice],
    };
    validate_view(&view).expect("valid choice list");

    let mut missing_options = view_node("theme", ViewNodeKind::Choice).expect("choice");
    missing_options.extensions.insert(
        crate::sdk::view::CHOICE_LIST_EXTENSION.to_owned(),
        json!(true),
    );
    let view = View {
        title: None,
        nodes: vec![missing_options],
    };
    assert_eq!(
        validate_view(&view).expect_err("missing options").code,
        ErrorCode::Usage
    );

    let mut wrong_kind = view_node("theme", ViewNodeKind::Text).expect("text");
    wrong_kind.extensions.insert(
        crate::sdk::view::CHOICE_LIST_EXTENSION.to_owned(),
        json!(true),
    );
    let view = View {
        title: None,
        nodes: vec![wrong_kind],
    };
    assert_eq!(
        validate_view(&view).expect_err("wrong kind").code,
        ErrorCode::Usage
    );
}

#[test]
fn apply_node_and_checkbox_ability_metadata_validate() {
    let apply = crate::sdk::view::apply_node("apply", "Apply").expect("apply node");
    assert_eq!(
        apply
            .extensions
            .get(crate::sdk::view::APPLY_ACTION_EXTENSION),
        Some(&json!(true))
    );
    let mut table = view_node("services_table", ViewNodeKind::Table).expect("table");
    table.extensions.insert(
        crate::sdk::view::ABILITIES_EXTENSION.to_owned(),
        json!({
            "version": 1,
            "kind": "checkbox-table",
            "row_key": {"column": 0, "argument": "name"},
            "selected": "logd",
            "columns": [
                {"id": "name", "label": "Service", "kind": "text"},
                {"id": "state", "label": "State", "kind": "checkbox", "on_tone": "success", "off_tone": "error",
                 "toggle": {"capability": "services.toggle", "arguments": {"name": "@row.key", "field": "state", "value": "@toggled"}}}
            ],
            "inspect": {"capability": "services.describe", "argument": "name", "format": "markdown"},
            "apply": {"label": "Apply"},
            "discard": {"label": "Discard"}
        }),
    );
    let view = View {
        title: None,
        nodes: vec![table, apply],
    };
    validate_view(&view).expect("abilities view");
    let mut bad = view_node("bad", ViewNodeKind::Table).expect("bad");
    bad.extensions.insert(
        crate::sdk::view::ABILITIES_EXTENSION.to_owned(),
        json!({"version": 1, "kind": "checkbox-table", "row_key": {"argument": "name"}, "columns": []}),
    );
    let view = View {
        title: None,
        nodes: vec![bad],
    };
    assert_eq!(
        validate_view(&view).expect_err("empty columns").code,
        ErrorCode::Usage
    );
}
