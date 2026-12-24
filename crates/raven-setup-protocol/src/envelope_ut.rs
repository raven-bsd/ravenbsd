// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::{Value, json};

use super::{Message, Method, RequestEnvelope, ResponseBody, ResponseEnvelope};
use crate::error::{ErrorCode, ProtocolError};
use crate::version::{ProtocolRange, ProtocolVersion};

const REQUEST_GOLDEN: &str = r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-42","method":"probe","params":{}}"#;
const SUCCESS_GOLDEN: &str = r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-42","ok":true,"result":{}}"#;

#[test]
fn request_matches_the_golden_wire_message() {
    let message = Message::Request(RequestEnvelope::new("req-42", Method::Probe, json!({})));
    assert_eq!(message.to_json().expect("serialize"), REQUEST_GOLDEN);
    let parsed = Message::from_json(REQUEST_GOLDEN).expect("parse request");
    assert_eq!(parsed, message);
    assert_eq!(parsed.protocol(), "raven-setup");
    assert_eq!(parsed.version(), ProtocolVersion::CURRENT);
    assert_eq!(parsed.id(), "req-42");
}

#[test]
fn success_response_matches_the_golden_wire_message() {
    let message = Message::Response(ResponseEnvelope::success("req-42", json!({})));
    assert_eq!(message.to_json().expect("serialize"), SUCCESS_GOLDEN);
    let parsed = Message::from_json(SUCCESS_GOLDEN).expect("parse response");
    assert_eq!(parsed, message);
    let Message::Response(response) = parsed else {
        panic!("expected response");
    };
    assert_eq!(response.result(), Some(&json!({})));
    assert!(response.error().is_none());
}

#[test]
fn error_response_matches_the_golden_payload() {
    let error = ProtocolError::new(ErrorCode::Stale, "class revision changed")
        .with_class("network")
        .with_session("s-7")
        .with_details(json!({"expected": "rev-opaque-12", "current": "rev-opaque-14"}));
    let message = Message::Response(ResponseEnvelope::failure("req-42", error.clone()));
    let serialized = message.to_json().expect("serialize");
    let expected = json!({
        "protocol": "raven-setup",
        "version": {"major": 1, "minor": 0},
        "id": "req-42",
        "ok": false,
        "error": {
            "code": "ESTALE",
            "message": "class revision changed",
            "class": "network",
            "session": "s-7",
            "details": {"expected": "rev-opaque-12", "current": "rev-opaque-14"}
        }
    });
    assert_eq!(
        serde_json::from_str::<Value>(&serialized).expect("serialized value"),
        expected
    );
    let parsed = Message::from_json(&serialized).expect("parse error response");
    assert_eq!(parsed, message);
    let Message::Response(response) = parsed else {
        panic!("expected response");
    };
    assert!(response.result().is_none());
    assert_eq!(response.error(), Some(&error));
}

#[test]
fn unknown_optional_fields_are_tolerated() {
    let request = r#"{
        "protocol": "raven-setup",
        "version": {"major": 1, "minor": 0, "patch": 9},
        "id": "req-1",
        "method": "catalog",
        "params": {},
        "future_optional": {"enabled": true}
    }"#;
    let parsed = Message::from_json(request).expect("request optional fields");
    assert_eq!(parsed.id(), "req-1");

    let response = r#"{
        "protocol": "raven-setup",
        "version": {"major": 1, "minor": 0},
        "id": "req-1",
        "ok": true,
        "result": {"modules": []},
        "future_optional": [1, 2, 3]
    }"#;
    let parsed = Message::from_json(response).expect("response optional fields");
    assert_eq!(
        parsed,
        Message::Response(ResponseEnvelope::success("req-1", json!({"modules": []})))
    );

    let error = r#"{
        "protocol": "raven-setup",
        "version": {"major": 1, "minor": 0},
        "id": "req-1",
        "ok": false,
        "error": {
            "code": "EUSAGE",
            "message": "bad input",
            "future_optional": true
        },
        "future_optional": "ignored"
    }"#;
    let parsed = Message::from_json(error).expect("error optional fields");
    assert_eq!(
        parsed,
        Message::Response(ResponseEnvelope::failure(
            "req-1",
            ProtocolError::new(ErrorCode::Usage, "bad input")
        ))
    );
}

#[test]
fn unknown_method_is_rejected_with_eusage() {
    let input = r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","method":"future_method","params":{}}"#;
    let error = Message::from_json(input).expect_err("unknown method");
    assert_eq!(error.code, ErrorCode::Usage);
}

#[test]
fn missing_required_fields_and_invalid_envelopes_are_rejected_with_eusage() {
    let cases = [
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","method":"probe"}"#,
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","method":"probe","params":[]}"#,
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"","method":"probe","params":{}}"#,
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","ok":true}"#,
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","ok":false}"#,
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","ok":true,"result":{},"error":{"code":"EUSAGE","message":"x"}}"#,
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","ok":false,"result":{},"error":{"code":"EUSAGE","message":"x"}}"#,
        r#"{"protocol":"raven-setup","version":{"major":1,"minor":0},"id":"req-1","ok":true,"result":{},"method":"probe","params":{}}"#,
        "not json",
    ];
    for input in cases {
        let error = Message::from_json(input).expect_err(input);
        assert_eq!(error.code, ErrorCode::Usage, "input: {input}");
    }
}

#[test]
fn incompatible_protocol_or_version_is_rejected_before_body_fields() {
    let major = r#"{"protocol":"raven-setup","version":{"major":2,"minor":0},"id":"req-1","method":"probe","params":{},"required_future_field":true}"#;
    assert_eq!(
        Message::from_json(major).expect_err("major").code,
        ErrorCode::Proto
    );

    let minor = r#"{"protocol":"raven-setup","version":{"major":1,"minor":1},"id":"req-1","method":"probe","params":{},"required_future_field":true}"#;
    assert_eq!(
        Message::from_json(minor).expect_err("minor").code,
        ErrorCode::Proto
    );

    let wrong_family = r#"{"protocol":"other","version":{"major":1,"minor":0},"id":"req-1","method":"probe","params":{}}"#;
    assert_eq!(
        Message::from_json(wrong_family).expect_err("family").code,
        ErrorCode::Proto
    );

    let wider = ProtocolRange::new(ProtocolVersion::new(1, 0), ProtocolVersion::new(1, 2));
    let parsed = Message::parse(minor, &wider).expect("minor within negotiated range");
    assert_eq!(parsed.version(), ProtocolVersion::new(1, 1));
    let mismatch =
        Message::parse_negotiated(minor, ProtocolVersion::CURRENT).expect_err("mismatch");
    assert_eq!(mismatch.code, ErrorCode::Proto);
    assert_eq!(
        parsed
            .validate_negotiated(ProtocolVersion::new(1, 1))
            .expect("selected version"),
        ()
    );
    assert_eq!(
        parsed.validate_version(&wider).expect("supported range"),
        ()
    );
    assert_eq!(
        parsed
            .validate_version(&ProtocolRange::CURRENT)
            .expect_err("outside current range")
            .code,
        ErrorCode::Proto
    );
}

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

#[test]
fn response_constructors_expose_typed_body() {
    let ok = ResponseEnvelope::success("r", json!({"x": 1}));
    assert!(matches!(ok.body, ResponseBody::Ok { .. }));
    let error = ResponseEnvelope::failure("r", ProtocolError::new(ErrorCode::Denied, "no"));
    assert!(matches!(error.body, ResponseBody::Error { .. }));
}
