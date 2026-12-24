// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use crate::sdk::{validate_arguments, validate_schema};
use crate::wire::ErrorCode;

fn schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "interface": {"type": "string", "minLength": 2, "maxLength": 16},
            "address": {"type": "string"},
            "mode": {"enum": ["dhcp", "static"]},
            "mtu": {"type": "integer", "minimum": 576, "maximum": 9000},
            "enabled": {"type": "boolean"},
            "routes": {
                "type": "array",
                "minItems": 1,
                "maxItems": 4,
                "items": {
                    "type": "object",
                    "properties": {"destination": {"type": "string"}},
                    "required": ["destination"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["interface", "mode"],
        "additionalProperties": false,
        "title": "Interface addressing"
    })
}

#[test]
fn valid_arguments_pass_and_schema_is_supported() {
    validate_schema(&schema()).expect("schema");
    let arguments = json!({
        "interface": "eth0",
        "mode": "static",
        "mtu": 1500,
        "enabled": true,
        "routes": [{"destination": "0.0.0.0/0"}]
    });
    validate_arguments(&schema(), &arguments).expect("valid arguments");
    validate_arguments(&json!({}), &json!(null)).expect("empty schema accepts any value");
}

#[test]
fn missing_required_wrong_type_enum_and_unknown_property_fail_with_usage() {
    let arguments = json!({"mode": "static"});
    let error = validate_arguments(&schema(), &arguments).expect_err("missing interface");
    assert_eq!(error.code, ErrorCode::Usage);
    assert!(error.message.contains("interface"));

    let arguments = json!({"interface": "eth0", "mode": "invalid"});
    let error = validate_arguments(&schema(), &arguments).expect_err("enum");
    assert_eq!(error.code, ErrorCode::Usage);

    let arguments = json!({"interface": "eth0", "mode": "static", "unknown": 1});
    let error = validate_arguments(&schema(), &arguments).expect_err("additional property");
    assert_eq!(error.code, ErrorCode::Usage);

    let arguments = json!({"interface": "eth0", "mode": "static", "mtu": 10});
    let error = validate_arguments(&schema(), &arguments).expect_err("minimum");
    assert_eq!(error.code, ErrorCode::Usage);

    let arguments = json!({"interface": "e", "mode": "static"});
    let error = validate_arguments(&schema(), &arguments).expect_err("min length");
    assert_eq!(error.code, ErrorCode::Usage);

    let arguments = json!({"interface": "eth0", "mode": "static", "routes": [{}]});
    let error = validate_arguments(&schema(), &arguments).expect_err("nested required");
    assert_eq!(error.code, ErrorCode::Usage);
}

#[test]
fn integers_booleans_and_const_are_checked() {
    let schema = json!({
        "type": "object",
        "properties": {
            "count": {"type": "integer", "const": 3},
            "ratio": {"type": "number"},
            "flag": {"type": "boolean"}
        },
        "required": ["count", "ratio", "flag"]
    });
    validate_arguments(&schema, &json!({"count": 3, "ratio": 1.5, "flag": false})).expect("valid");
    assert_eq!(
        validate_arguments(&schema, &json!({"count": 3.5, "ratio": 1.5, "flag": false}))
            .expect_err("float is not integer")
            .code,
        ErrorCode::Usage
    );
    assert_eq!(
        validate_arguments(&schema, &json!({"count": 4, "ratio": 1.5, "flag": false}))
            .expect_err("const")
            .code,
        ErrorCode::Usage
    );
    assert_eq!(
        validate_arguments(&schema, &json!({"count": 3, "ratio": "x", "flag": false}))
            .expect_err("type")
            .code,
        ErrorCode::Usage
    );
}

#[test]
fn unsupported_or_malformed_schema_keywords_fail_closed() {
    let error =
        validate_schema(&json!({"oneOf": [{"type": "object"}]})).expect_err("unsupported keyword");
    assert_eq!(error.code, ErrorCode::Usage);
    assert!(error.message.contains("oneOf"));

    let error = validate_schema(&json!({"type": "not-a-type"})).expect_err("bad type");
    assert_eq!(error.code, ErrorCode::Usage);

    let error = validate_schema(&json!({"required": "interface"})).expect_err("bad required");
    assert_eq!(error.code, ErrorCode::Usage);

    let error = validate_arguments(&json!({"$ref": "#/defs/x"}), &json!({}))
        .expect_err("unsupported in arguments");
    assert_eq!(error.code, ErrorCode::Usage);
}
