// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use crate::catalog::{CapabilityDescriptor, CapabilityKind, ConfirmedCommitDescriptor};
use crate::sdk::Dispatcher;
use crate::session::{InvokeParams, InvokeResult};
use crate::transaction::TransactionSemantics;
use crate::wire::{
    ErrorCode, FeatureSet, HelloParams, HelloResult, Method, ProtocolRange, ProtocolVersion,
    RequestEnvelope, ResponseBody, ResponseEnvelope,
};

fn query_capability() -> CapabilityDescriptor {
    CapabilityDescriptor {
        id: "interfaces.status".to_owned(),
        kind: CapabilityKind::Query,
        summary: "Show interface status".to_owned(),
        schema: json!({
            "type": "object",
            "properties": {"interface": {"type": "string"}},
            "required": ["interface"],
            "additionalProperties": false
        }),
        semantics: None,
        confirmed_commit: None,
    }
}

fn mutation_capability() -> CapabilityDescriptor {
    CapabilityDescriptor {
        id: "interfaces.address".to_owned(),
        kind: CapabilityKind::Mutation,
        summary: "Set interface addressing".to_owned(),
        schema: json!({"type": "object", "properties": {}}),
        semantics: Some(TransactionSemantics::Compensating),
        confirmed_commit: Some(ConfirmedCommitDescriptor {
            supported: true,
            min_seconds: 15,
            max_seconds: 300,
        }),
    }
}

fn dispatcher() -> Dispatcher {
    let mut dispatcher = Dispatcher::new(ProtocolRange::CURRENT).expect("dispatcher");
    dispatcher
        .register(query_capability(), |arguments: serde_json::Value| {
            Ok(InvokeResult::query(json!({
                "interface": arguments["interface"],
                "up": true
            })))
        })
        .expect("register query");
    dispatcher
        .register(mutation_capability(), |_| {
            Ok(InvokeResult::mutation("draft-opaque-2"))
        })
        .expect("register mutation");
    dispatcher
}

#[test]
fn typed_dispatch_validates_arguments_and_returns_invoke_result() {
    let dispatcher = dispatcher();
    let result = dispatcher
        .invoke("interfaces.status", &json!({"interface": "eth0"}))
        .expect("invoke");
    assert_eq!(
        result,
        InvokeResult::query(json!({"interface": "eth0", "up": true}))
    );
    let mutation = dispatcher
        .invoke("interfaces.address", &json!({}))
        .expect("mutation");
    assert_eq!(mutation, InvokeResult::mutation("draft-opaque-2"));
}

#[test]
fn invalid_arguments_unknown_capability_and_duplicate_registration_fail() {
    let mut dispatcher = dispatcher();
    let error = dispatcher
        .invoke("interfaces.status", &json!({}))
        .expect_err("missing required");
    assert_eq!(error.code, ErrorCode::Usage);

    let error = dispatcher
        .invoke(
            "interfaces.status",
            &json!({"interface": "eth0", "extra": true}),
        )
        .expect_err("additional property");
    assert_eq!(error.code, ErrorCode::Usage);

    let error = dispatcher
        .invoke("missing.capability", &json!({}))
        .expect_err("unknown capability");
    assert_eq!(error.code, ErrorCode::Unavailable);

    let error = dispatcher
        .register(query_capability(), |_| Ok(InvokeResult::query(json!({}))))
        .expect_err("duplicate");
    assert_eq!(error.code, ErrorCode::Conflict);

    let mut bad = Dispatcher::new(ProtocolRange::CURRENT).expect("dispatcher");
    let mut invalid_schema = query_capability();
    invalid_schema.schema = json!({"oneOf": [{"type": "object"}]});
    let error = bad
        .register(invalid_schema, |_| Ok(InvokeResult::query(json!({}))))
        .expect_err("unsupported schema");
    assert_eq!(error.code, ErrorCode::Usage);
}

#[test]
fn schema_returns_action_metadata() {
    let dispatcher = dispatcher();
    let schema = dispatcher.schema("interfaces.address").expect("schema");
    assert_eq!(schema.capability, "interfaces.address");
    assert_eq!(schema.schema, json!({"type": "object", "properties": {}}));
    let action = schema.action.expect("action");
    assert_eq!(action.kind, CapabilityKind::Mutation);
    assert_eq!(action.semantics, Some(TransactionSemantics::Compensating));
    assert_eq!(
        action
            .confirmed_commit
            .as_ref()
            .expect("confirmed")
            .max_seconds,
        300
    );
    assert_eq!(
        dispatcher.schema("missing").expect_err("missing").code,
        ErrorCode::Unavailable
    );
}

#[test]
fn handle_request_dispatches_hello_schema_and_invoke() {
    let dispatcher = dispatcher().with_features(["view.table"].into_iter().collect::<FeatureSet>());

    let hello = RequestEnvelope::new(
        "req-1",
        Method::Hello,
        serde_json::to_value(HelloParams {
            protocol_range: ProtocolRange::new(
                ProtocolVersion::new(1, 0),
                ProtocolVersion::new(1, 2),
            ),
            client_features: None,
        })
        .expect("hello params"),
    );
    let response = dispatcher.handle_request(&hello);
    let ResponseBody::Ok { result } = response.body else {
        panic!("hello failed");
    };
    let hello_result: HelloResult = serde_json::from_value(result).expect("hello result");
    assert_eq!(hello_result.protocol, ProtocolVersion::new(1, 0));
    assert_eq!(hello_result.server, "raven-setup-sdk");
    assert!(
        hello_result
            .features
            .expect("features")
            .contains("view.table")
    );

    let schema = RequestEnvelope::new(
        "req-2",
        Method::Schema,
        json!({"capability": "interfaces.status"}),
    );
    let response = dispatcher.handle_request(&schema);
    let ResponseBody::Ok { result } = response.body else {
        panic!("schema failed");
    };
    assert_eq!(result["capability"], json!("interfaces.status"));

    let invoke = RequestEnvelope::new(
        "req-3",
        Method::Invoke,
        serde_json::to_value(InvokeParams {
            session: "s-7".to_owned(),
            capability: "interfaces.status".to_owned(),
            arguments: json!({"interface": "eth0"}),
        })
        .expect("invoke params"),
    );
    let response = dispatcher.handle_request(&invoke);
    assert_eq!(response.id, "req-3");
    let ResponseBody::Ok { result } = response.body else {
        panic!("invoke failed");
    };
    let invoke_result: InvokeResult = serde_json::from_value(result).expect("invoke result");
    assert_eq!(
        invoke_result,
        InvokeResult::query(json!({"interface": "eth0", "up": true}))
    );
}

#[test]
fn handle_request_maps_errors_to_failed_envelopes() {
    let dispatcher = dispatcher();
    let invalid = RequestEnvelope::new(
        "req-4",
        Method::Invoke,
        serde_json::to_value(InvokeParams {
            session: "s-7".to_owned(),
            capability: "interfaces.status".to_owned(),
            arguments: json!({}),
        })
        .expect("invoke params"),
    );
    let response = dispatcher.handle_request(&invalid);
    assert!(response.result().is_none());
    assert_eq!(response.error().expect("error").code, ErrorCode::Usage);

    let unsupported = RequestEnvelope::new("req-5", Method::View, json!({}));
    let response = dispatcher.handle_request(&unsupported);
    assert_eq!(response.error().expect("error").code, ErrorCode::Usage);

    let mut wrong_version = RequestEnvelope::new("req-6", Method::Schema, json!({}));
    wrong_version.version = ProtocolVersion::new(1, 1);
    let response = dispatcher.handle_request(&wrong_version);
    assert_eq!(response.error().expect("error").code, ErrorCode::Proto);

    let malformed = RequestEnvelope::new("req-7", Method::Schema, json!({"wrong": "shape"}));
    let response = dispatcher.handle_request(&malformed);
    let ResponseEnvelope { body, .. } = response;
    assert!(matches!(body, ResponseBody::Error { error } if error.code == ErrorCode::Usage));
}
