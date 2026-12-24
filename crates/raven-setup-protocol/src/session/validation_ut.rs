// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{ValidateParams, ValidationIssue, ValidationResult};

#[test]
fn validation_messages_round_trip() {
    let params = ValidateParams {
        session: "s-7".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&params).expect("params"),
        json!({"session": "s-7"})
    );
    let result = ValidationResult {
        valid: false,
        errors: vec![ValidationIssue {
            path: Some("interfaces.eth0.mode".to_owned()),
            code: Some("E_INVALID".to_owned()),
            message: "mode is required".to_owned(),
        }],
        warnings: Vec::new(),
        draft_revision: "draft-opaque-1".to_owned(),
    };
    assert_eq!(
        serde_json::from_value::<ValidationResult>(
            serde_json::to_value(&result).expect("serialize")
        )
        .expect("deserialize"),
        result
    );
}
