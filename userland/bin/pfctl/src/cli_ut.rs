// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! CLI tests: argument forms, exit codes and dry-run behaviour.

use super::*;
use alloc::collections::BTreeMap;

struct MemoryLoader {
    files: BTreeMap<String, String>,
}

impl FileLoader for MemoryLoader {
    fn read(&self, path: &str) -> Result<String, String> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| String::from("not found"))
    }
}

fn loader() -> MemoryLoader {
    let mut files = BTreeMap::new();
    files.insert(
        String::from("pf.conf"),
        String::from("pass in all\nblock out all\n"),
    );
    files.insert(
        String::from("table.txt"),
        String::from("10.0.0.1\n!10.0.0.2\n"),
    );
    files.insert(String::from("bad.conf"), String::from("pass frobnicate\n"));
    MemoryLoader { files }
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|value| value.to_string()).collect()
}

#[test]
fn dry_run_prints_the_normalized_config() {
    let outcome = run(&args(&["-n", "-v", "-f", "pf.conf"]), &loader());
    assert_eq!(outcome.exit_code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "pass in all flags any keep state\nblock drop out all\n"
    );
}

#[test]
fn clustered_nv_is_accepted() {
    let outcome = run(&args(&["-nv", "-f", "pf.conf"]), &loader());
    assert_eq!(outcome.exit_code, 0, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("pass in all"));
}

#[test]
fn a_parse_error_exits_one_with_the_file_and_line() {
    let outcome = run(&args(&["-nv", "-f", "bad.conf"]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stderr.contains("bad.conf:1:"), "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("unexpected token"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn loading_without_n_is_refused_until_the_abi_exists() {
    let outcome = run(&args(&["-v", "-f", "pf.conf"]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stderr.contains("K273"), "{}", outcome.stderr);
}

#[test]
fn a_missing_file_is_an_error() {
    let outcome = run(&args(&["-n", "-f", "absent.conf"]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stderr.contains("absent.conf"), "{}", outcome.stderr);
}

#[test]
fn no_action_prints_usage_and_exits_one() {
    let outcome = run(&args(&[]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(
        outcome.stderr.contains("usage: pfctl"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn help_exits_zero() {
    let outcome = run(&args(&["-h"]), &loader());
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.stdout.contains("usage: pfctl"));
}

#[test]
fn table_dry_run_prints_the_table_and_negation() {
    let outcome = run(
        &args(&["-n", "-v", "-t", "web", "-T", "add", "-f", "table.txt"]),
        &loader(),
    );
    assert_eq!(outcome.exit_code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "table <web> { 10.0.0.1 !10.0.0.2 }\n");
}

#[test]
fn table_show_needs_the_abi() {
    let outcome = run(&args(&["-t", "web", "-T", "show"]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stderr.contains("K273"), "{}", outcome.stderr);
}

#[test]
fn macro_definitions_come_from_d() {
    let outcome = run(
        &args(&["-nv", "-D", "ext=em0", "-f", "macro.conf"]),
        &MemoryLoader {
            files: {
                let mut files = BTreeMap::new();
                files.insert(
                    String::from("macro.conf"),
                    String::from("pass in on $ext all\n"),
                );
                files
            },
        },
    );
    assert_eq!(outcome.exit_code, 0, "{}", outcome.stderr);
    assert!(
        outcome.stdout.contains("pass in on em0 all"),
        "{}",
        outcome.stdout
    );
}

#[test]
fn an_undefined_macro_is_a_line_numbered_error() {
    let outcome = run(
        &args(&["-nv", "-f", "undefined.conf"]),
        &MemoryLoader {
            files: {
                let mut files = BTreeMap::new();
                files.insert(
                    String::from("undefined.conf"),
                    String::from("pass in on $missing all\n"),
                );
                files
            },
        },
    );
    assert_eq!(outcome.exit_code, 1);
    assert!(
        outcome.stderr.contains("undefined.conf:1:"),
        "{}",
        outcome.stderr
    );
    assert!(outcome.stderr.contains("missing"), "{}", outcome.stderr);
}

#[test]
fn unknown_options_are_refused() {
    let outcome = run(&args(&["-Q"]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(
        outcome.stderr.contains("unknown option"),
        "{}",
        outcome.stderr
    );
}

fn active_loader(text: &str) -> MemoryLoader {
    let mut files = BTreeMap::new();
    files.insert(String::from("/etc/pf.conf"), String::from(text));
    MemoryLoader { files }
}

#[test]
fn show_shipped_rules_including_both_ssh_listeners() {
    let policy = include_str!("../../../../profiles/0.1.0-ufs.d/pf.conf");
    let outcome = run(&args(&["-sr"]), &active_loader(policy));
    assert_eq!(outcome.exit_code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        include_str!("../../../../tests/fixtures/pfctl/0.1.0-ufs.rules.stdout")
    );
}

#[test]
fn show_rules_prints_the_active_ruleset() {
    let outcome = run(
        &args(&["-sr"]),
        &active_loader("pass in on lo all\nblock out all\n"),
    );
    assert_eq!(outcome.exit_code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "pass in on lo all flags any keep state\nblock drop out all\n"
    );
    assert!(outcome.stderr.is_empty(), "{}", outcome.stderr);
}

#[test]
fn show_rules_accepts_a_separate_modifier_argument() {
    let outcome = run(
        &args(&["-s", "rules"]),
        &active_loader("pass out quick on eth0 proto udp all keep state\n"),
    );
    assert_eq!(outcome.exit_code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "pass out quick on eth0 proto udp all keep state\n"
    );
}

#[test]
fn show_rules_uses_an_explicit_file_as_the_source() {
    let outcome = run(&args(&["-sr", "-f", "pf.conf"]), &loader());
    assert_eq!(outcome.exit_code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "pass in all flags any keep state\nblock drop out all\n"
    );
}

#[test]
fn show_rules_keeps_anchor_calls_in_load_order() {
    let outcome = run(
        &args(&["-sr"]),
        &active_loader("anchor \"spam\"\npass in all\n"),
    );
    assert_eq!(outcome.exit_code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "anchor \"spam\"\npass in all flags any keep state\n"
    );
}

#[test]
fn show_states_requires_the_state_abi() {
    let outcome = run(&args(&["-ss"]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stdout.is_empty(), "{}", outcome.stdout);
    assert!(outcome.stderr.contains("states"), "{}", outcome.stderr);
    assert!(outcome.stderr.contains("K273"), "{}", outcome.stderr);
}

#[test]
fn show_info_requires_the_status_abi() {
    let outcome = run(&args(&["-si"]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stdout.is_empty(), "{}", outcome.stdout);
    assert!(outcome.stderr.contains("info"), "{}", outcome.stderr);
    assert!(outcome.stderr.contains("K273"), "{}", outcome.stderr);
}

#[test]
fn unknown_show_modifier_is_refused() {
    let outcome = run(&args(&["-sn"]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(
        outcome.stderr.contains("unknown show modifier"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn show_rules_without_a_ruleset_fails_closed() {
    let outcome = run(
        &args(&["-sr"]),
        &MemoryLoader {
            files: BTreeMap::new(),
        },
    );
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stdout.is_empty(), "{}", outcome.stdout);
    assert!(
        outcome.stderr.contains("/etc/pf.conf"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn show_rules_parse_errors_are_line_numbered() {
    let outcome = run(&args(&["-sr"]), &active_loader("pass frobnicate\n"));
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stdout.is_empty(), "{}", outcome.stdout);
    assert!(
        outcome.stderr.contains("/etc/pf.conf:1:"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn show_requires_a_modifier_value() {
    let outcome = run(&args(&["-s"]), &loader());
    assert_eq!(outcome.exit_code, 1);
    assert!(
        outcome.stderr.contains("needs a value"),
        "{}",
        outcome.stderr
    );
}
