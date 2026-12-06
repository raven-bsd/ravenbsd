// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the `ls` colour policy.

use super::clicolor_suppresses;

#[test]
fn clicolor_zero_keeps_help_plain() {
    assert!(clicolor_suppresses(None, Some("0")));
    assert!(!clicolor_suppresses(None, Some("1")));
    assert!(!clicolor_suppresses(None, None));
}

#[test]
fn clicolor_force_overrides_the_off_switch() {
    assert!(!clicolor_suppresses(Some("1"), Some("0")));
    assert!(clicolor_suppresses(Some("0"), Some("0")));
}
