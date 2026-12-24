// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use serde_json::json;

use super::{ProtocolRange, ProtocolVersion, negotiate};
use crate::error::ErrorCode;

fn version(major: u16, minor: u16) -> ProtocolVersion {
    ProtocolVersion::new(major, minor)
}

fn range(min_major: u16, min_minor: u16, max_major: u16, max_minor: u16) -> ProtocolRange {
    ProtocolRange::new(version(min_major, min_minor), version(max_major, max_minor))
}

#[test]
fn version_round_trips_and_displays() {
    let value = version(1, 2);
    assert_eq!(
        serde_json::to_value(value).expect("serialize"),
        json!({"major": 1, "minor": 2})
    );
    let parsed: ProtocolVersion =
        serde_json::from_value(json!({"major": 1, "minor": 2})).expect("deserialize");
    assert_eq!(parsed, value);
    assert_eq!(value.to_string(), "1.2");
}

#[test]
fn range_validation_accepts_same_major_and_rejects_bad_bounds() {
    assert!(range(1, 0, 1, 2).validate().is_ok());
    assert!(ProtocolRange::CURRENT.validate().is_ok());

    let reversed = range(1, 3, 1, 2).validate().expect_err("reversed");
    assert_eq!(reversed.code, ErrorCode::Proto);

    let cross_major = range(1, 0, 2, 0).validate().expect_err("cross major");
    assert_eq!(cross_major.code, ErrorCode::Proto);
}

#[test]
fn range_contains_inclusive_bounds_within_one_major() {
    let range = range(1, 1, 1, 3);
    assert!(!range.contains(version(1, 0)));
    assert!(range.contains(version(1, 1)));
    assert!(range.contains(version(1, 2)));
    assert!(range.contains(version(1, 3)));
    assert!(!range.contains(version(1, 4)));
    assert!(!range.contains(version(2, 1)));
}

#[test]
fn negotiate_selects_the_highest_common_minor() {
    let selected = negotiate(&range(1, 0, 1, 2), &range(1, 1, 1, 4)).expect("common 1.2");
    assert_eq!(selected, version(1, 2));

    let exact = negotiate(&range(1, 0, 1, 0), &range(1, 0, 1, 5)).expect("common 1.0");
    assert_eq!(exact, version(1, 0));
}

#[test]
fn negotiate_rejects_no_common_major_or_minor() {
    let major = negotiate(&range(1, 0, 1, 2), &range(2, 0, 2, 3)).expect_err("major");
    assert_eq!(major.code, ErrorCode::Proto);

    let minor = negotiate(&range(1, 1, 1, 2), &range(1, 3, 1, 4)).expect_err("minor");
    assert_eq!(minor.code, ErrorCode::Proto);
}

#[test]
fn negotiate_rejects_an_invalid_range() {
    let error = negotiate(&range(1, 4, 1, 2), &ProtocolRange::CURRENT).expect_err("invalid");
    assert_eq!(error.code, ErrorCode::Proto);
}
