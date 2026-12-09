// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the identity name decoder.

use super::*;

#[test]
fn a_valid_identity_name_is_text() {
    assert_eq!(text(b"root"), Ok("root"));
    assert_eq!(text(b"user name"), Ok("user name"));
}

#[test]
fn a_non_utf8_identity_name_is_missing() {
    assert_eq!(text(&[0xff, 0xfe]), Err(ENOENT));
}
