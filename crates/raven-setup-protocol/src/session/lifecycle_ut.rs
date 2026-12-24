// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{OpenSessionParams, OpenSessionResult, SessionParams};

#[test]
fn session_messages_round_trip() {
    let open = OpenSessionParams {
        class: "network".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&open).expect("open"),
        json!({"class": "network"})
    );
    let close = SessionParams {
        session: "s-7".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&close).expect("close"),
        json!({"session": "s-7"})
    );
    let result = OpenSessionResult {
        session: "s-7".to_owned(),
        revision: "rev-opaque-14".to_owned(),
        draft_revision: "draft-opaque-1".to_owned(),
        state: json!({}),
        view: None,
    };
    assert_eq!(
        serde_json::from_value::<OpenSessionResult>(
            serde_json::to_value(&result).expect("serialize")
        )
        .expect("deserialize"),
        result
    );
}
