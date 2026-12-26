// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::AssetMetadata;
use raven_setup::wire::ErrorCode;

#[test]
fn asset_metadata_round_trips_through_toml() {
    let asset = AssetMetadata {
        asset_tag: " RAVEN-0042 ".to_owned(),
        owner: "Operations".to_owned(),
        location: "Lab rack 1".to_owned(),
        role: "server".to_owned(),
        environment: "production".to_owned(),
        support_until: "2027-06-30".to_owned(),
        notes: "Primary CMDB host\nSpare PSU installed".to_owned(),
    }
    .normalized();
    let text = asset.render_toml().expect("render");
    assert!(text.contains("[asset]"));
    assert!(text.contains("asset_tag = \"RAVEN-0042\""));
    let parsed = AssetMetadata::parse_toml(&text).expect("parse");
    assert_eq!(parsed, asset);
    assert!(parsed.validate_issues().is_empty());
}

#[test]
fn missing_asset_table_loads_defaults() {
    assert_eq!(
        AssetMetadata::parse_toml("").expect("empty"),
        AssetMetadata::default()
    );
    assert_eq!(
        AssetMetadata::parse_toml("[asset]\nowner = \"ops\"\n").expect("partial"),
        AssetMetadata {
            owner: "ops".to_owned(),
            ..AssetMetadata::default()
        }
    );
}

#[test]
fn asset_toml_rejects_unknown_fields() {
    let error = AssetMetadata::parse_toml("[asset]\nserial = \"x\"\n").expect_err("unknown");
    assert_eq!(error.code, ErrorCode::Unavailable);
    let error = AssetMetadata::parse_toml("[asset]\nasset_tag = 7\n").expect_err("type");
    assert_eq!(error.code, ErrorCode::Unavailable);
}

#[test]
fn draft_parsing_normalizes_and_rejects_wrong_types() {
    let asset = AssetMetadata::from_draft(&json!({
        "asset_tag": "  tag  ",
        "owner": " team ",
        "notes": " line 1\nline 2 ",
        "snapshot_requested": true
    }))
    .expect("draft");
    assert_eq!(asset.asset_tag, "tag");
    assert_eq!(asset.owner, "team");
    assert_eq!(asset.notes, "line 1\nline 2");
    let error = AssetMetadata::from_draft(&json!({"asset_tag": 3})).expect_err("type");
    assert_eq!(error.code, ErrorCode::Validation);
    assert!(AssetMetadata::from_draft(&json!([])).is_err());
}

#[test]
fn validation_checks_dates_lengths_and_control_characters() {
    let asset = AssetMetadata {
        asset_tag: "x".repeat(65),
        owner: "bad\nname".to_owned(),
        location: "ok".to_owned(),
        role: "ok".to_owned(),
        environment: "ok".to_owned(),
        support_until: "2025-02-29".to_owned(),
        notes: "tab\tand newline\nok".to_owned(),
    };
    let issues = asset.validate_issues();
    let paths: Vec<&str> = issues
        .iter()
        .filter_map(|issue| issue.path.as_deref())
        .collect();
    assert!(paths.contains(&"asset_tag"));
    assert!(paths.contains(&"owner"));
    assert!(paths.contains(&"support_until"));
    assert!(!paths.contains(&"notes"));
    let valid = AssetMetadata {
        support_until: "2028-02-29".to_owned(),
        notes: "a\tb\nc".to_owned(),
        ..AssetMetadata::default()
    };
    assert!(valid.validate_issues().is_empty());
}

#[test]
fn support_until_allows_empty_or_calendar_dates() {
    let valid = AssetMetadata {
        support_until: "2026-12-31".to_owned(),
        ..AssetMetadata::default()
    };
    assert!(valid.validate_issues().is_empty());
    for invalid in ["2026-13-01", "2026-1-1", "2026-04-31", "2026-00-10", "soon"] {
        let asset = AssetMetadata {
            support_until: invalid.to_owned(),
            ..AssetMetadata::default()
        };
        assert!(
            !asset.validate_issues().is_empty(),
            "{invalid} should be rejected"
        );
    }
}
