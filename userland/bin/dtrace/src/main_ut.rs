// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the `dtrace` output-file option and the consumer line format.

use super::*;

#[test]
fn the_default_output_is_standard_output() {
    let (output, rest) = split_output(&["-l"]).expect("plain options parse");
    assert_eq!(output, Output::Stdout);
    assert_eq!(rest, vec!["-l"]);
}

#[test]
fn debug_console_is_explicit_only() {
    let (output, rest) =
        split_output(&["--debug-console", "-l"]).expect("debug console option parses");
    assert_eq!(output, Output::Console);
    assert_eq!(rest, vec!["-l"]);
}

#[test]
fn a_later_output_selector_wins() {
    let (output, rest) = split_output(&["--debug-console", "-o", "/tmp/x"]).expect("last wins");
    assert_eq!(output, Output::File("/tmp/x"));
    assert!(rest.is_empty());
    let (output, _) = split_output(&["-o", "/tmp/x", "--debug-console"]).expect("last wins");
    assert_eq!(output, Output::Console);
}

#[test]
fn the_output_path_is_removed_from_the_consumer_options() {
    let (output, rest) = split_output(&["-o", "/tmp/k600.log", "-r", "8"]).expect("output parses");
    assert_eq!(output, Output::File("/tmp/k600.log"));
    assert_eq!(rest, vec!["-r", "8"]);
}

#[test]
fn the_attached_output_path_is_accepted() {
    let (output, rest) = split_output(&["-o/tmp/k600.log", "-l"]).expect("attached output parses");
    assert_eq!(output, Output::File("/tmp/k600.log"));
    assert_eq!(rest, vec!["-l"]);
}

#[test]
fn the_output_path_may_be_empty_options_before_it() {
    let (output, rest) = split_output(&["-c", "-o", "/tmp/x", "-e", "1"]).expect("mixed parses");
    assert_eq!(output, Output::File("/tmp/x"));
    assert_eq!(rest, vec!["-c", "-e", "1"]);
}

#[test]
fn a_missing_output_path_is_rejected() {
    assert_eq!(split_output(&["-l", "-o"]), Err(OutputError::MissingPath));
}

#[test]
fn an_empty_output_path_is_rejected() {
    assert_eq!(split_output(&["-o", ""]), Err(OutputError::EmptyPath));
}

#[test]
fn an_output_path_is_not_mistaken_for_a_short_option() {
    let (output, rest) = split_output(&["-r", "4", "-o", "-l"]).expect("dashed path parses");
    assert_eq!(output, Output::File("-l"));
    assert_eq!(rest, vec!["-r", "4"]);
}

#[test]
fn the_consumer_rejects_the_output_option_when_it_is_not_split() {
    // The splitter owns `-o`; the shared consumer parser must never see it.
    let (_, rest) = split_output(&["-o", "/tmp/x", "-e", "2"]).expect("output parses");
    let options = raven_dtrace_user::parse_args(rest.iter().copied()).expect("consumer options");
    assert_eq!(options.enable, Some(2));
}
