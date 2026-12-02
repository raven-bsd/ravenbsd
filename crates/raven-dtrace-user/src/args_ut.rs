// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the command-line parser.

use super::*;

#[test]
fn an_empty_line_is_empty() {
    assert_eq!(parse_args([]), Ok(Options::default()));
    assert!(Options::default().is_empty());
}

#[test]
fn flags_are_collected() {
    let options = parse_args(["-l", "-s", "-u", "-c"]).expect("options");
    assert!(options.list);
    assert!(options.stats);
    assert!(options.usdt);
    assert!(options.clear);
    assert!(!options.is_empty());
}

#[test]
fn values_are_parsed() {
    let options =
        parse_args(["-e", "1", "-d", "2", "-r", "10", "-p", "41", "-t", "42"]).expect("options");
    assert_eq!(options.enable, Some(1));
    assert_eq!(options.disable, Some(2));
    assert_eq!(options.read, Some(10));
    assert_eq!(options.pid, Some(41));
    assert_eq!(options.thread, Some(42));
}

#[test]
fn process_selection_is_not_an_empty_action() {
    assert!(!parse_args(["-p", "7"]).expect("options").is_empty());
}

#[test]
fn process_selection_alias_is_parsed() {
    assert_eq!(parse_args(["--pid", "9"]).expect("options").pid, Some(9));
}

#[test]
fn follow_is_a_flag() {
    assert!(parse_args(["-f"]).expect("options").follow);
    assert!(!parse_args(["-p", "1"]).expect("options").follow);
}

#[test]
fn thread_selection_is_not_an_empty_action() {
    assert!(!parse_args(["-t", "7"]).expect("options").is_empty());
}

#[test]
fn thread_selection_alias_is_parsed() {
    assert_eq!(
        parse_args(["--thread", "9"]).expect("options").thread,
        Some(9)
    );
}

#[test]
fn thread_selection_is_accepted() {
    assert!(parse_args(["-t", "7"]).is_ok());
}

#[test]
fn help_is_a_flag() {
    assert!(parse_args(["-h"]).expect("options").help);
    assert!(parse_args(["--help"]).expect("options").help);
}

#[test]
fn unknown_missing_and_invalid_values_are_rejected() {
    assert_eq!(parse_args(["-x"]), Err(ArgError::Unknown));
    assert_eq!(parse_args(["-e"]), Err(ArgError::MissingValue));
    assert_eq!(parse_args(["-d"]), Err(ArgError::MissingValue));
    assert_eq!(parse_args(["-r"]), Err(ArgError::MissingValue));
    assert_eq!(parse_args(["-t"]), Err(ArgError::MissingValue));
    assert_eq!(parse_args(["-p"]), Err(ArgError::MissingValue));
    assert_eq!(parse_args(["-e", "x"]), Err(ArgError::InvalidValue));
    assert_eq!(parse_args(["-r", "x"]), Err(ArgError::InvalidValue));
    assert_eq!(parse_args(["-t", "x"]), Err(ArgError::InvalidValue));
    assert_eq!(parse_args(["-p", "x"]), Err(ArgError::InvalidValue));
    assert_eq!(parse_args(["-t", "-1"]), Err(ArgError::InvalidValue));
    assert_eq!(parse_args(["-p", "-1"]), Err(ArgError::InvalidValue));
}
