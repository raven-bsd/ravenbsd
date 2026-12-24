// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{ErrorCode, ProtocolError};

const EXPECTED_CODES: [(&str, u8); 21] = [
    ("EUSAGE", 2),
    ("EUNAVAILABLE", 5),
    ("EAUTH", 3),
    ("EDENIED", 3),
    ("EVALIDATION", 2),
    ("ECONFLICT", 4),
    ("ESTALE", 4),
    ("EPLANCONSUMED", 4),
    ("EUNSUPPORTED", 5),
    ("EUNSUPPORTEDVIEW", 5),
    ("EPROTO", 5),
    ("EAPPLY", 1),
    ("EPARTIAL", 1),
    ("EROLLBACK", 1),
    ("ERECOVERY", 5),
    ("EOPERATION", 1),
    ("ECANCELLED", 1),
    ("EPENDING", 4),
    ("EAGENTDISABLED", 5),
    ("EJOURNAL", 1),
    ("EBUSY", 4),
];

#[test]
fn every_stable_code_has_exact_wire_spelling_and_exit_status() {
    assert_eq!(ErrorCode::ALL.len(), EXPECTED_CODES.len());
    for (code, (wire, exit)) in ErrorCode::ALL.into_iter().zip(EXPECTED_CODES) {
        assert_eq!(code.as_str(), wire);
        assert_eq!(code.to_string(), wire);
        assert_eq!(code.exit_status(), exit, "exit status for {wire}");
        assert_ne!(code.exit_status(), 0, "errors never exit zero: {wire}");
        assert_eq!(
            serde_json::to_value(code).expect("serialize code"),
            json!(wire)
        );
        let parsed: ErrorCode = serde_json::from_value(json!(wire)).expect("deserialize code");
        assert_eq!(parsed, code);
    }
}

#[test]
fn protocol_error_matches_the_golden_error_payload() {
    let error = ProtocolError::new(ErrorCode::Stale, "class revision changed")
        .with_class("network")
        .with_session("s-7")
        .with_details(json!({"expected": "rev-opaque-12", "current": "rev-opaque-14"}));
    let expected = json!({
        "code": "ESTALE",
        "message": "class revision changed",
        "class": "network",
        "session": "s-7",
        "details": {"expected": "rev-opaque-12", "current": "rev-opaque-14"}
    });
    assert_eq!(serde_json::to_value(&error).expect("serialize"), expected);
    assert_eq!(
        serde_json::from_value::<ProtocolError>(expected).expect("deserialize"),
        error
    );
    assert_eq!(error.to_string(), "ESTALE: class revision changed");
}

#[test]
fn protocol_error_omits_absent_optional_fields_and_ignores_unknown_optional_fields() {
    let error = ProtocolError::new(ErrorCode::Usage, "bad arguments");
    assert_eq!(
        serde_json::to_value(&error).expect("serialize"),
        json!({"code": "EUSAGE", "message": "bad arguments"})
    );
    let parsed: ProtocolError = serde_json::from_value(json!({
        "code": "EUSAGE",
        "message": "bad arguments",
        "future_detail": {"accepted": true}
    }))
    .expect("unknown optional tolerated");
    assert_eq!(parsed, error);
}
