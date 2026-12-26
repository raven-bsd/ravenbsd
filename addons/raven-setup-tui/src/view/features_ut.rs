// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use raven_setup::sdk::view::{
    CHOICE_LIST_EXTENSION, CHOICE_LIST_FEATURE, DROPDOWN_EXTENSION, DROPDOWN_FEATURE,
    OPTIONS_EXTENSION,
};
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
fn dropdown_requires_the_advertised_feature_and_can_fall_back_to_radio() {
    let mut dropdown = node("size", ViewNodeKind::Choice);
    dropdown.value = Some(json!("5 MB"));
    dropdown.required = Some(vec![DROPDOWN_FEATURE.to_owned()]);
    dropdown
        .extensions
        .insert(DROPDOWN_EXTENSION.to_owned(), json!(true));
    dropdown.extensions.insert(
        OPTIONS_EXTENSION.to_owned(),
        json!(["1 MB", "5 MB", "Custom..."]),
    );
    let mut fallback = node("size_fallback", ViewNodeKind::Choice);
    fallback.value = Some(json!("5 MB"));
    fallback.extensions.insert(
        OPTIONS_EXTENSION.to_owned(),
        json!(["1 MB", "5 MB", "Custom..."]),
    );
    dropdown.fallback = Some(Box::new(fallback));
    let view = View {
        title: None,
        nodes: vec![dropdown.clone()],
    };
    let negotiated = ClientCapabilities::tui()
        .negotiate(&view)
        .expect("dropdown supported");
    assert_eq!(negotiated, view);
    let without = ClientCapabilities::tui().without(DROPDOWN_FEATURE);
    let negotiated = without.negotiate(&view).expect("radio fallback");
    assert_eq!(negotiated.nodes[0].id, "size_fallback");
    assert!(
        !negotiated.nodes[0]
            .extensions
            .contains_key(DROPDOWN_EXTENSION)
    );

    let mut strict = dropdown;
    strict.fallback = None;
    let view = View {
        title: None,
        nodes: vec![strict],
    };
    let error = without
        .negotiate(&view)
        .expect_err("missing dropdown feature fails closed");
    assert_eq!(error.code, ErrorCode::UnsupportedView);
    assert!(error.message.contains(DROPDOWN_FEATURE));
}

#[test]
fn choice_list_requires_its_feature_and_falls_back_to_radio() {
    let mut list = node("theme", ViewNodeKind::Choice);
    list.value = Some(json!("ravenbsd"));
    list.required = Some(vec![CHOICE_LIST_FEATURE.to_owned()]);
    list.extensions
        .insert(CHOICE_LIST_EXTENSION.to_owned(), json!(true));
    list.extensions
        .insert(OPTIONS_EXTENSION.to_owned(), json!(["ravenbsd", "mono"]));
    let mut fallback = node("theme_fallback", ViewNodeKind::Choice);
    fallback.value = Some(json!("ravenbsd"));
    fallback
        .extensions
        .insert(OPTIONS_EXTENSION.to_owned(), json!(["ravenbsd", "mono"]));
    list.fallback = Some(Box::new(fallback));
    let view = View {
        title: None,
        nodes: vec![list],
    };
    let negotiated = ClientCapabilities::tui()
        .negotiate(&view)
        .expect("list supported");
    assert_eq!(negotiated, view);
    let without = ClientCapabilities::tui().without(CHOICE_LIST_FEATURE);
    let negotiated = without.negotiate(&view).expect("radio fallback");
    assert_eq!(negotiated.nodes[0].id, "theme_fallback");
    assert!(
        !negotiated.nodes[0]
            .extensions
            .contains_key(CHOICE_LIST_EXTENSION)
    );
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
