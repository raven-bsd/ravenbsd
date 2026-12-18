// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn empty_file_uses_defaults() {
    let (config, warnings) = parse("");
    assert_eq!(config, Config::default());
    assert!(warnings.is_empty());
}

#[test]
fn parses_both_keys() {
    let (config, warnings) = parse("exit_when_exits = shell\nexit_when_settled = true\n");
    assert_eq!(config.exit_when_exits.as_deref(), Some("shell"));
    assert!(config.exit_when_settled);
    assert!(warnings.is_empty());
}

#[test]
fn quoted_values_are_accepted() {
    let (config, warnings) = parse("exit_when_exits = \"rsh\"\nexit_when_settled = \"false\"\n");
    assert_eq!(config.exit_when_exits.as_deref(), Some("rsh"));
    assert!(!config.exit_when_settled);
    assert!(warnings.is_empty());
}

#[test]
fn comments_and_blank_lines_are_ignored() {
    let (config, warnings) = parse("# comment\n\n  exit_when_settled = true  # trailing\n");
    assert!(config.exit_when_settled);
    assert!(warnings.is_empty());
}

#[test]
fn unknown_keys_are_warned_and_ignored() {
    let (config, warnings) = parse("colour = blue\nexit_when_settled = true\n");
    assert!(config.exit_when_settled);
    assert_eq!(warnings, ["unknown key colour"]);
}

#[test]
fn bad_booleans_are_warnings() {
    let (config, warnings) = parse("exit_when_settled = yes\n");
    assert!(!config.exit_when_settled);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("true or false"));
}

#[test]
fn invalid_service_names_are_warnings() {
    let (config, warnings) = parse("exit_when_exits = Not A Name\n");
    assert!(config.exit_when_exits.is_none());
    assert_eq!(warnings.len(), 1);
}

#[test]
fn malformed_lines_are_warnings() {
    let (_, warnings) = parse("this is not a setting\n= value\nkey =\n");
    assert_eq!(warnings.len(), 3);
}

#[test]
fn duplicate_keys_use_the_last_value() {
    let (config, _) = parse("exit_when_settled = true\nexit_when_settled = false\n");
    assert!(!config.exit_when_settled);
}

#[test]
fn unmatched_quotes_fall_back_to_the_literal() {
    let (config, warnings) = parse("exit_when_exits = \"shell\n");
    assert!(config.exit_when_exits.is_none());
    assert_eq!(warnings.len(), 1);
}

#[test]
fn boot_trace_is_an_explicit_option() {
    assert!(!parse("").0.boot_trace);
    let (config, warnings) = parse("boot_trace = true");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(config.boot_trace);
    assert!(!parse("boot_trace = true\nboot_trace = false").0.boot_trace);
    let (config, warnings) = parse("boot_trace = yes");
    assert!(!config.boot_trace);
    assert_eq!(warnings.len(), 1);
}
