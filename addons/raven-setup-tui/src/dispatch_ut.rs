// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{Command, parse, usage};

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn empty_and_help_arguments_show_usage() {
    assert_eq!(parse(Vec::<String>::new()), Ok(Command::Help));
    assert_eq!(parse(args(&["help"])), Ok(Command::Help));
    assert_eq!(parse(args(&["--help"])), Ok(Command::Help));
    assert!(usage().contains("raven setup"));
    assert!(usage().contains("raven service"));
}

#[test]
fn setup_preserves_its_options() {
    assert_eq!(
        parse(args(&["setup", "--demo", "--page", "services/services"])),
        Ok(Command::Setup(args(&[
            "--demo",
            "--page",
            "services/services"
        ])))
    );
}

#[test]
fn service_passes_domain_arguments_through() {
    assert_eq!(
        parse(args(&["service", "restart", "sshd", "--yes"])),
        Ok(Command::Service(args(&["restart", "sshd", "--yes"])))
    );
    assert_eq!(
        parse(args(&["service"])),
        Ok(Command::Service(Vec::new()))
    );
}

#[test]
fn unknown_top_level_commands_are_rejected() {
    let error = parse(args(&["agent", "hi"])).expect_err("agent not yet public");
    assert!(error.contains("unknown command `agent`"));
    assert!(parse(args(&["services", "list"])).is_err());
}
