// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use serde_json::json;

use super::{
    AccessibilityMetadata, ActionBinding, View, ViewNode, ViewNodeKind, ViewParams, ViewResult,
};
use crate::session::{ValidationIssue, ValidationResult};

#[test]
fn view_model_round_trips_and_preserves_additive_node_fields() {
    let mut extensions = BTreeMap::new();
    extensions.insert("future_widget_hint".to_owned(), json!({"collapsed": true}));
    let node = ViewNode {
        id: "addressing".to_owned(),
        kind: ViewNodeKind::Section,
        label: Some("Addressing".to_owned()),
        title: None,
        help: Some("Interface addressing".to_owned()),
        value: None,
        children: vec![ViewNode {
            id: "mode".to_owned(),
            kind: ViewNodeKind::Choice,
            label: Some("Mode".to_owned()),
            title: None,
            help: None,
            value: Some(json!("dhcp")),
            children: Vec::new(),
            action: None,
            fallback: Some(Box::new(ViewNode {
                id: "mode_fallback".to_owned(),
                kind: ViewNodeKind::Text,
                label: Some("Mode".to_owned()),
                title: None,
                help: None,
                value: Some(json!("dhcp")),
                children: Vec::new(),
                action: None,
                fallback: None,
                required: None,
                accessibility: None,
                extensions: BTreeMap::new(),
            })),
            required: Some(vec!["view.choice".to_owned()]),
            accessibility: Some(AccessibilityMetadata {
                label: Some("Interface mode".to_owned()),
                description: None,
                role: Some("radiogroup".to_owned()),
            }),
            extensions,
        }],
        action: Some(ActionBinding {
            capability: "interfaces.address".to_owned(),
            arguments: Some(json!({"interface": "eth0"})),
        }),
        fallback: None,
        required: None,
        accessibility: None,
        extensions: BTreeMap::new(),
    };
    let view = View {
        title: Some("Interfaces".to_owned()),
        nodes: vec![node],
    };
    let value = serde_json::to_value(&view).expect("serialize");
    assert_eq!(
        value["nodes"][0]["children"][0]["future_widget_hint"]["collapsed"],
        json!(true)
    );
    let parsed: View = serde_json::from_value(value).expect("deserialize");
    assert_eq!(parsed, view);

    let result = ViewResult {
        class: "network".to_owned(),
        page: "interfaces".to_owned(),
        revision: "rev-1".to_owned(),
        draft_revision: "draft-1".to_owned(),
        state: json!({}),
        view,
        validation: ValidationResult {
            valid: true,
            errors: Vec::new(),
            warnings: vec![ValidationIssue {
                path: Some("interfaces.eth0.mode".to_owned()),
                code: Some("W_EXTERNAL".to_owned()),
                message: "persistent differs from running".to_owned(),
            }],
            draft_revision: "draft-1".to_owned(),
        },
    };
    let value = serde_json::to_value(&result).expect("view result");
    assert_eq!(
        serde_json::from_value::<ViewResult>(value).expect("parse view result"),
        result
    );
    let params = ViewParams {
        session: "s-7".to_owned(),
        page: "interfaces".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&params).expect("params"),
        json!({"session": "s-7", "page": "interfaces"})
    );
}
