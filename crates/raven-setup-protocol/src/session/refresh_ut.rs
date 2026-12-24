// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{ConflictDetails, RefreshParams, RefreshPolicy, RefreshResult};

#[test]
fn refresh_messages_round_trip() {
    let params = RefreshParams {
        session: "s-7".to_owned(),
        policy: Some(RefreshPolicy::Merge),
    };
    let value = serde_json::to_value(&params).expect("serialize params");
    assert_eq!(
        serde_json::from_value::<RefreshParams>(value).expect("parse params"),
        params
    );
    let result = RefreshResult {
        revision: "rev-opaque-14".to_owned(),
        draft_revision: "draft-opaque-2".to_owned(),
        conflict: Some(ConflictDetails {
            expected: "rev-opaque-13".to_owned(),
            current: "rev-opaque-14".to_owned(),
            message: Some("class revision changed".to_owned()),
        }),
        view: None,
    };
    let value = serde_json::to_value(&result).expect("serialize result");
    assert_eq!(
        serde_json::from_value::<RefreshResult>(value).expect("parse result"),
        result
    );
}
