// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeMap;

use raven_setup::session::{ViewNode, ViewNodeKind};
use serde_json::{Value, json};

use super::{
    BINDING_EXTENSION, DROPDOWN_EXTENSION, FieldBinding, FormField, OPTIONS_EXTENSION,
    OptionsBinding, SchemaForm, SchemaKind,
};

fn text_node(id: &str, value: &str) -> ViewNode {
    ViewNode {
        id: id.to_owned(),
        kind: ViewNodeKind::Text,
        label: Some("Theme".to_owned()),
        title: None,
        help: None,
        value: Some(json!(value)),
        children: Vec::new(),
        action: None,
        fallback: None,
        required: None,
        accessibility: None,
        extensions: BTreeMap::new(),
    }
}

fn numeric_node(id: &str, value: &str) -> ViewNode {
    let mut node = text_node(id, value);
    node.kind = ViewNodeKind::Numeric;
    node.label = Some("MTU".to_owned());
    node
}

#[test]
fn slider_uses_declared_step_and_range() {
    use crossterm::event::KeyCode;
    let mut node = numeric_node("level", "25");
    node.value = Some(json!(25));
    node.required = Some(vec!["view.numeric.slider".into()]);
    node.extensions.insert(
        "x-setup-slider".into(),
        json!({"min":0,"max":100,"step":5,"suffix":"%"}),
    );
    let mut field = FormField::from_node(&node, &[]).unwrap();
    field.control.handle_key(&KeyCode::Right.into());
    assert_eq!(field.control.text(), "30");
    field.control.handle_key(&KeyCode::Home.into());
    assert_eq!(field.control.text(), "0");
    field.control.handle_key(&KeyCode::End.into());
    assert_eq!(field.control.text(), "100");
}

#[test]
fn schema_form_validates_required_integer_enum_and_json_before_submit() {
    let schema = json!({
        "type": "object",
        "properties": {
            "port": {"type": "integer", "title": "Port", "description": "Listen port"},
            "proto": {"type": "string", "enum": ["tcp", "udp"]},
            "enabled": {"type": "boolean", "default": false},
            "colors": {"type": "object"}
        },
        "required": ["port"],
        "additionalProperties": false
    });
    let mut form = SchemaForm::from_schema("network.set", &schema).expect("form");
    assert_eq!(form.fields.len(), 4);
    assert!(form.fields.iter().any(|field| field.name == "enabled"
        && matches!(field.kind, SchemaKind::Boolean)
        && !field.required));
    assert!(form.fields.iter().any(|field| field.name == "proto"
        && matches!(&field.kind, SchemaKind::Enum(values) if values == &vec!["tcp".to_owned(), "udp".to_owned()])));
    assert!(
        form.fields
            .iter()
            .any(|field| field.name == "port" && field.required)
    );

    let error = form.validate().expect_err("port required");
    assert!(error.contains("port"), "{error}");
    assert!(form.error_for("port").is_some());

    assert!(form.set_text("port", "not-a-number"));
    let error = form.validate().expect_err("port integer");
    assert!(error.contains("port"), "{error}");
    assert!(form.error_for("port").is_some());

    assert!(form.set_text("port", "443"));
    assert!(!form.select_option("proto", 2), "out of range rejected");
    assert!(form.select_option("proto", 1));
    assert!(form.set_text("colors", "{bad json"));
    let error = form.validate().expect_err("json invalid");
    assert!(error.contains("colors"), "{error}");

    assert!(form.set_text("colors", "{\"accent\":\"#00ff00\"}"));
    let arguments = form.validate().expect("valid");
    assert_eq!(
        arguments,
        json!({
            "port": 443,
            "proto": "udp",
            "enabled": false,
            "colors": {"accent": "#00ff00"}
        })
    );
    assert!(form.error_for("port").is_none());
}

#[test]
fn view_field_binding_merges_base_and_validates_schema() {
    let mut node = text_node("theme_name", "raven-violet");
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({
            "capability": "themes.set",
            "argument": "name",
            "base": {"variant": "dark"}
        }),
    );
    node.extensions.insert(
        OPTIONS_EXTENSION.to_owned(),
        json!({"capability": "themes.list", "result_path": "themes"}),
    );
    assert_eq!(
        FieldBinding::from_node(&node),
        Some(FieldBinding {
            capability: "themes.set".to_owned(),
            argument: "name".to_owned(),
            base: json!({"variant": "dark"})
                .as_object()
                .cloned()
                .expect("object"),
        })
    );
    assert_eq!(
        OptionsBinding::from_node(&node),
        Some(OptionsBinding {
            capability: "themes.list".to_owned(),
            result_path: "themes".to_owned(),
        })
    );
    let mut field = FormField::from_node(&node, &[]).expect("field");
    field.schema = Some(json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "minLength": 4},
            "variant": {"type": "string"}
        }
    }));
    field.control.set_text("x");
    let error = field.commit_arguments().expect_err("too short");
    assert!(error.contains("name"), "{error}");
    assert!(field.error.is_some());

    field.control.set_text("mono");
    let (capability, arguments) = field.commit_arguments().expect("valid").expect("bound");
    assert_eq!(capability, "themes.set");
    assert_eq!(arguments, json!({"name": "mono", "variant": "dark"}));
}

#[test]
fn numeric_field_rejects_non_numeric_values_and_converts_integers() {
    let mut node = numeric_node("mtu", "1500");
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({"capability": "network.set", "argument": "mtu"}),
    );
    let mut field = FormField::from_node(&node, &[]).expect("field");
    field.schema = Some(json!({
        "type": "object",
        "properties": {"mtu": {"type": "integer"}}
    }));
    field.control.set_text("big");
    let error = field.validate_value().expect_err("not numeric");
    assert!(
        error.contains("number") || error.contains("integer"),
        "{error}"
    );
    field.control.set_text("9000");
    let (capability, arguments) = field.commit_arguments().expect("valid").expect("bound");
    assert_eq!(capability, "network.set");
    assert_eq!(arguments, json!({"mtu": 9000}));
}

#[test]
fn choice_field_requires_a_known_option() {
    let mut node = text_node("mode", "dhcp");
    node.kind = ViewNodeKind::Choice;
    node.extensions.insert(
        BINDING_EXTENSION.to_owned(),
        json!({"capability": "network.set", "argument": "mode"}),
    );
    let mut field =
        FormField::from_node(&node, &["dhcp".to_owned(), "static".to_owned()]).expect("choice");
    assert_eq!(field.control.options(), vec!["dhcp", "static"]);
    assert_eq!(field.control.selected(), 0);
    field.control.select(1);
    field.schema = Some(json!({
        "type": "object",
        "properties": {"mode": {"type": "string", "enum": ["dhcp", "static"]}}
    }));
    let (_, arguments) = field.commit_arguments().expect("valid").expect("bound");
    assert_eq!(arguments, json!({"mode": "static"}));
}

#[test]
fn dropdown_control_opens_selects_and_reports_its_value() {
    let mut node = text_node("size", "5 MB");
    node.kind = ViewNodeKind::Choice;
    node.label = Some("Rotate after".to_owned());
    node.extensions.insert(
        OPTIONS_EXTENSION.to_owned(),
        json!(["1 MB", "5 MB", "Custom..."]),
    );
    node.extensions
        .insert(DROPDOWN_EXTENSION.to_owned(), json!(true));
    let options = node
        .extensions
        .get(OPTIONS_EXTENSION)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut field = FormField::from_node(&node, &options).expect("dropdown field");
    assert!(field.control.is_dropdown());
    assert_eq!(field.control.text(), "5 MB");
    assert!(!field.control.dropdown_open());
    field.control.open_dropdown();
    assert!(field.control.dropdown_open());
    assert_eq!(field.control.height(20), 4);
    field.control.move_dropdown_highlight(1);
    assert!(field.control.confirm_dropdown());
    assert!(!field.control.dropdown_open());
    assert_eq!(field.control.choice_value(), "Custom...");
    field.control.set_text("1 MB");
    assert_eq!(field.control.text(), "1 MB");
}

#[test]
fn schematic_and_view_controls_use_square_selection_symbols() {
    let mut choice = text_node("mode", "Mode");
    choice.kind = ViewNodeKind::Choice;
    let field = FormField::from_node(&choice, &["a".to_owned(), "b".to_owned()]).expect("choice");
    match &field.control {
        crate::view::FieldControl::Choice { radio } => {
            assert_eq!(radio.checked_symbol, "▣");
            assert_eq!(radio.unchecked_symbol, "☐");
            assert_eq!(radio.symbol_width, 1);
        }
        _ => panic!("expected choice"),
    }
    let mut boolean = text_node("flag", "Flag");
    boolean.kind = ViewNodeKind::Boolean;
    boolean.value = Some(json!(true));
    let field = FormField::from_node(&boolean, &[]).expect("boolean");
    match &field.control {
        crate::view::FieldControl::Boolean { checkbox } => {
            assert_eq!(checkbox.checked_symbol, "☑");
            assert_eq!(checkbox.unchecked_symbol, "☐");
            assert_eq!(checkbox.symbol_width, 1);
        }
        _ => panic!("expected boolean"),
    }
    let schema = SchemaForm::from_schema(
        "fixture.set",
        &json!({"type":"object","properties":{"mode":{"type":"string","enum":["a","b"]}}}),
    )
    .expect("schema form");
    match &schema.fields[0].control {
        crate::view::FieldControl::Choice { radio } => {
            assert_eq!(radio.checked_symbol, "▣");
            assert_eq!(radio.unchecked_symbol, "☐");
        }
        _ => panic!("expected enum choice"),
    }
}
