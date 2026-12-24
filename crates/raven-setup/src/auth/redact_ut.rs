// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{redact_error, redact_sensitive};
use crate::wire::{ErrorCode, ProtocolError};

#[test]
fn secret_bearing_keys_are_redacted_recursively() {
    let value = json!({
        "interface": "eth0",
        "password": "hunter2",
        "nested": {
            "wifi_secret": "s3cr3t",
            "list": [{"passphrase": "abc"}, {"ok": true}]
        }
    });
    let redacted = redact_sensitive(&value);
    assert_eq!(redacted["interface"], json!("eth0"));
    assert_eq!(redacted["password"], json!("<redacted>"));
    assert_eq!(redacted["nested"]["wifi_secret"], json!("<redacted>"));
    assert_eq!(
        redacted["nested"]["list"][0]["passphrase"],
        json!("<redacted>")
    );
    assert_eq!(redacted["nested"]["list"][1]["ok"], json!(true));
    assert!(!redacted.to_string().contains("hunter2"));
    assert!(!redacted.to_string().contains("s3cr3t"));
    assert!(!redacted.to_string().contains("abc"));
}

#[test]
fn error_details_are_redacted() {
    let error = ProtocolError::new(ErrorCode::Usage, "bad input")
        .with_details(json!({"password": "hunter2", "field": "interface"}));
    let redacted = redact_error(&error);
    assert_eq!(
        redacted.details.as_ref().expect("details")["password"],
        json!("<redacted>")
    );
    assert_eq!(
        redacted.details.as_ref().expect("details")["field"],
        json!("interface")
    );
    assert_eq!(redacted.code, ErrorCode::Usage);
}
