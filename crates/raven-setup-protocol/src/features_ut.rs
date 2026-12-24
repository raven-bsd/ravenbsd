// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::FeatureSet;
use crate::error::ErrorCode;

fn features(items: &[&str]) -> FeatureSet {
    items.iter().copied().collect()
}

#[test]
fn feature_set_serializes_as_a_sorted_json_array() {
    let set = features(&["view.wizard", "view.table", "operation.async"]);
    assert_eq!(
        serde_json::to_value(&set).expect("serialize"),
        json!(["operation.async", "view.table", "view.wizard"])
    );
    let parsed: FeatureSet =
        serde_json::from_value(json!(["view.wizard", "operation.async", "view.table"]))
            .expect("deserialize");
    assert_eq!(parsed, set);
}

#[test]
fn missing_reports_only_absent_required_features() {
    let advertised = features(&["view.table", "operation.async"]);
    let required = features(&["view.table", "confirmed_commit"]);
    let missing = advertised.missing(&required);
    assert_eq!(missing, features(&["confirmed_commit"]));
    assert!(missing.contains("confirmed_commit"));
    assert!(!missing.contains("view.table"));
    assert_eq!(missing.len(), 1);
    assert_eq!(missing.iter().collect::<Vec<_>>(), vec!["confirmed_commit"]);
}

#[test]
fn require_all_fails_closed_on_missing_required_features() {
    let advertised = features(&["view.table"]);
    let required = features(&["view.table", "confirmed_commit"]);
    let error = advertised
        .require_all(&required)
        .expect_err("missing feature");
    assert_eq!(error.code, ErrorCode::Proto);
    assert!(error.message.contains("confirmed_commit"));
    assert_eq!(
        error.details,
        Some(json!({"missing_features": ["confirmed_commit"]}))
    );

    assert!(advertised.require_all(&features(&["view.table"])).is_ok());
    assert!(FeatureSet::new().is_empty());
    assert!(advertised.require_all(&FeatureSet::new()).is_ok());
}
