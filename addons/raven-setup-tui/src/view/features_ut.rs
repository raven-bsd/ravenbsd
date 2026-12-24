// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use raven_setup::session::{View, ViewNode, ViewNodeKind};
use raven_setup::wire::ErrorCode;
use serde_json::json;

use super::ClientCapabilities;

fn node(id: &str, kind: ViewNodeKind) -> ViewNode {
    ViewNode {
        id: id.to_owned(),
        kind,
        label: None,
        title: None,
        help: None,
        value: None,
        children: Vec::new(),
        action: None,
        fallback: None,
        required: None,
        accessibility: None,
        extensions: BTreeMap::new(),
    }
}

#[test]
fn required_unsupported_feature_fails_with_eunsupportedview() {
    let mut wizard = node("setup_wizard", ViewNodeKind::Wizard);
    wizard.required = Some(vec!["view.wizard".to_owned()]);
    let view = View {
        title: Some("Wizard".to_owned()),
        nodes: vec![wizard],
    };
    let caps = ClientCapabilities::tui().without("view.wizard");
    let error = caps.negotiate(&view).expect_err("wizard unsupported");
    assert_eq!(error.code, ErrorCode::UnsupportedView);
    assert!(error.message.contains("setup_wizard"), "{}", error.message);
    assert!(error.message.contains("view.wizard"), "{}", error.message);
    let details = error.details.expect("details");
    assert_eq!(details["node"], json!("setup_wizard"));
    assert_eq!(details["missing_features"], json!(["view.wizard"]));
}

#[test]
fn optional_fallback_is_used_when_feature_is_unsupported() {
    let mut fallback = node("ports_fallback", ViewNodeKind::List);
    fallback.value = Some(json!(["eth0", "eth1"]));
    let mut table = node("ports_table", ViewNodeKind::Table);
    table.required = Some(vec!["view.table".to_owned()]);
    table.fallback = Some(Box::new(fallback));
    let view = View {
        title: Some("Ports".to_owned()),
        nodes: vec![table],
    };
    let caps = ClientCapabilities::tui().without("view.table");
    let negotiated = caps.negotiate(&view).expect("fallback used");
    assert_eq!(negotiated.nodes.len(), 1);
    assert_eq!(negotiated.nodes[0].id, "ports_fallback");
    assert_eq!(negotiated.nodes[0].kind, ViewNodeKind::List);
}

#[test]
fn safety_control_is_never_silently_downgraded() {
    let mut fallback = node("secret_readonly", ViewNodeKind::ReadOnly);
    fallback.value = Some(json!("************"));
    let mut secret = node("password", ViewNodeKind::Secret);
    secret.required = Some(vec!["view.secret".to_owned()]);
    secret.fallback = Some(Box::new(fallback));
    let view = View {
        title: Some("Credentials".to_owned()),
        nodes: vec![secret],
    };
    let caps = ClientCapabilities::tui().without("view.secret");
    let error = caps.negotiate(&view).expect_err("secret required");
    assert_eq!(error.code, ErrorCode::UnsupportedView);
}

#[test]
fn supported_view_round_trips_unchanged() {
    let mut choice = node("mode", ViewNodeKind::Choice);
    choice.value = Some(json!("dhcp"));
    choice.required = Some(vec!["view.choice".to_owned()]);
    let view = View {
        title: Some("Interfaces".to_owned()),
        nodes: vec![choice],
    };
    let negotiated = ClientCapabilities::tui()
        .negotiate(&view)
        .expect("supported");
    assert_eq!(negotiated, view);
}
