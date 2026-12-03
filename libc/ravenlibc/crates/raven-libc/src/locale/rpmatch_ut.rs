// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn c_locale_yes_expression_returns_one() {
    assert_eq!(rpmatch_bytes(b"y"), 1);
    assert_eq!(rpmatch_bytes(b"Y"), 1);
    assert_eq!(rpmatch_bytes(b"yes"), 1);
    assert_eq!(rpmatch_bytes(b"Yes, remove it"), 1);
}

#[test]
fn c_locale_no_expression_returns_zero() {
    assert_eq!(rpmatch_bytes(b"n"), 0);
    assert_eq!(rpmatch_bytes(b"N"), 0);
    assert_eq!(rpmatch_bytes(b"no"), 0);
    assert_eq!(rpmatch_bytes(b"No, keep it"), 0);
}

#[test]
fn unmatched_empty_and_other_answers_return_minus_one() {
    assert_eq!(rpmatch_bytes(b""), -1);
    assert_eq!(rpmatch_bytes(b"maybe"), -1);
    assert_eq!(rpmatch_bytes(b"1"), -1);
    assert_eq!(rpmatch_bytes(b" yes"), -1);
}
