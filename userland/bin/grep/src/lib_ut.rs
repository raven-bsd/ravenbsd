// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for `grep`.

use raven_libc_regex::Regex;

use super::{ColorWhen, Report, color_enabled, compile, parse, process};

fn opts(pattern: &str) -> super::Options<'_> {
    super::Options {
        pattern,
        ..super::Options::default()
    }
}

fn compile_ok(options: &super::Options<'_>) -> Regex {
    match compile(options) {
        Ok(regex) => regex,
        Err(_) => panic!("pattern did not compile"),
    }
}

fn process_ok(
    regex: &Regex,
    name: Option<&str>,
    show_name: bool,
    data: &[u8],
    options: &super::Options<'_>,
) -> Report {
    match process(regex, name, show_name, data, options) {
        Ok(report) => report,
        Err(_) => panic!("process failed"),
    }
}

#[test]
fn parse_flags_and_files() {
    let options = parse(["-i", "-n", "-E", "pat", "a", "b"]).unwrap();
    assert!(options.ignore_case);
    assert!(options.line_number);
    assert!(options.extended);
    assert_eq!(options.pattern, "pat");
    assert_eq!(options.files, vec!["a", "b"]);
    assert!(parse(["-x", "pat"]).is_err());
}

#[test]
fn demo_argv_parses_color_always() {
    let options = match parse(["--color=always", "root", "/etc/passwd"]) {
        Ok(options) => options,
        Err(error) => panic!("demo argv rejected: {error:?}"),
    };
    assert_eq!(options.color, ColorWhen::Always);
    assert_eq!(options.pattern, "root");
    assert_eq!(options.files, vec!["/etc/passwd"]);
}

#[test]
fn bare_color_and_colour_alias_parse() {
    let bare = match parse(["--color", "root", "/etc/passwd"]) {
        Ok(options) => options,
        Err(error) => panic!("bare --color rejected: {error:?}"),
    };
    assert_eq!(bare.color, ColorWhen::Always);
    let alias = match parse(["--colour=never", "root", "/etc/passwd"]) {
        Ok(options) => options,
        Err(error) => panic!("--colour rejected: {error:?}"),
    };
    assert_eq!(alias.color, ColorWhen::Never);
    assert_eq!(alias.pattern, "root");
}

#[test]
fn color_defaults_to_never_and_parses_every_value() {
    assert_eq!(parse(["root"]).unwrap().color, ColorWhen::Never);
    assert_eq!(
        parse(["--color=auto", "root"]).unwrap().color,
        ColorWhen::Auto
    );
    assert_eq!(
        parse(["--color=always", "root"]).unwrap().color,
        ColorWhen::Always
    );
    assert_eq!(
        parse(["--color=never", "root"]).unwrap().color,
        ColorWhen::Never
    );
    assert_eq!(
        parse(["--color=sometimes", "root"]),
        Err(super::UsageError::InvalidColorWhen)
    );
}

#[test]
fn double_dash_keeps_the_color_text_as_a_pattern() {
    let options = parse(["--", "--color=always"]).unwrap();
    assert_eq!(options.pattern, "--color=always");
    assert_eq!(options.color, ColorWhen::Never);
}

#[test]
fn auto_color_follows_the_terminal_policy() {
    assert!(color_enabled(ColorWhen::Auto, false, false, false));
    assert!(!color_enabled(ColorWhen::Auto, true, false, false));
    assert!(!color_enabled(ColorWhen::Auto, false, true, false));
    assert!(!color_enabled(ColorWhen::Auto, false, false, true));
    assert!(color_enabled(ColorWhen::Always, true, true, true));
    assert!(!color_enabled(ColorWhen::Never, false, false, false));
}

#[test]
fn basic_regex_matches_and_reports_lines() {
    let options = opts("b");
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"a\nb\nc\n", &options);
    assert!(report.matched);
    assert_eq!(report.count, 1);
    assert_eq!(report.output, vec!["b"]);
}

#[test]
fn extended_and_fixed_modes() {
    let mut options = opts("b+");
    options.extended = true;
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"bbb\n", &options);
    assert!(report.matched);

    let mut options = opts("a.b");
    options.fixed = true;
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"a.b\naxb\n", &options);
    assert_eq!(report.count, 1);
    assert_eq!(report.output, vec!["a.b"]);
}

#[test]
fn ignore_case_invert_and_number() {
    let mut options = opts("ABC");
    options.ignore_case = true;
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"abc\n", &options);
    assert!(report.matched);

    options.invert = true;
    options.line_number = true;
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"abc\ndef\n", &options);
    assert_eq!(report.output, vec!["2:def"]);
}

#[test]
fn count_and_file_modes() {
    let mut options = opts("x");
    options.count = true;
    let regex = compile_ok(&options);
    let report = process_ok(&regex, Some("a"), true, b"x\nx\n", &options);
    assert_eq!(report.count, 2);
    assert_eq!(report.output, vec!["a:2"]);

    options.count = false;
    options.files_with_matches = true;
    let regex = compile_ok(&options);
    let report = process_ok(&regex, Some("a"), true, b"x\n", &options);
    assert_eq!(report.output, vec!["a"]);
}

#[test]
fn no_match_is_false() {
    let options = opts("z");
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"a\nb\n", &options);
    assert!(!report.matched);
    assert_eq!(report.count, 0);
}

#[test]
fn always_wraps_the_match_with_ms_from_grep_colors() {
    let options = super::Options {
        pattern: "root",
        color: ColorWhen::Always,
        grep_colors: Some("ms=01;32"),
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(
        &regex,
        Some("/etc/passwd"),
        false,
        b"root:x:0:0\n",
        &options,
    );
    assert_eq!(report.output, vec!["\x1b[01;32mroot\x1b[0m:x:0:0"]);
}

#[test]
fn always_defaults_the_match_sgr_to_01_31() {
    let options = super::Options {
        pattern: "root",
        color: ColorWhen::Always,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(
        &regex,
        Some("/etc/passwd"),
        false,
        b"root:x:0:0\n",
        &options,
    );
    assert_eq!(report.output, vec!["\x1b[01;31mroot\x1b[0m:x:0:0"]);
}

#[test]
fn grep_colors_selects_the_ms_field() {
    let options = super::Options {
        pattern: "root",
        color: ColorWhen::Always,
        grep_colors: Some("sl=:ms=01;33:cx="),
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"root\n", &options);
    assert_eq!(report.output, vec!["\x1b[01;33mroot\x1b[0m"]);

    let options = super::Options {
        pattern: "root",
        color: ColorWhen::Always,
        grep_colors: Some("ms=:sl=01;30"),
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"root\n", &options);
    assert_eq!(report.output, vec!["\x1b[01;31mroot\x1b[0m"]);
}

#[test]
fn auto_color_renders_only_when_the_policy_allows_it() {
    let options = super::Options {
        pattern: "root",
        color: ColorWhen::Auto,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"root\n", &options);
    assert_eq!(report.output, vec!["\x1b[01;31mroot\x1b[0m"]);

    let options = super::Options {
        pattern: "root",
        color: ColorWhen::Auto,
        term_dumb: true,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"root\n", &options);
    assert_eq!(report.output, vec!["root"]);
}

#[test]
fn never_leaves_the_line_without_escapes() {
    let options = super::Options {
        pattern: "root",
        color: ColorWhen::Never,
        grep_colors: Some("ms=01;32"),
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(
        &regex,
        Some("/etc/passwd"),
        false,
        b"root:x:0:0\n",
        &options,
    );
    assert_eq!(report.output, vec!["root:x:0:0"]);
}

#[test]
fn every_match_on_one_line_is_wrapped() {
    let options = super::Options {
        pattern: "ab",
        color: ColorWhen::Always,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"abab\n", &options);
    assert_eq!(
        report.output,
        vec!["\x1b[01;31mab\x1b[0m\x1b[01;31mab\x1b[0m"]
    );

    let options = super::Options {
        pattern: "a",
        color: ColorWhen::Always,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"a1b2a\n", &options);
    assert_eq!(
        report.output,
        vec!["\x1b[01;31ma\x1b[0m1b2\x1b[01;31ma\x1b[0m"]
    );
}

#[test]
fn zero_length_match_does_not_loop() {
    let options = super::Options {
        pattern: "x*",
        color: ColorWhen::Always,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"abcd\n", &options);
    assert_eq!(report.output, vec!["abcd"]);

    let options = super::Options {
        pattern: "a*",
        color: ColorWhen::Always,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"ba\n", &options);
    assert_eq!(report.output, vec!["b\x1b[01;31ma\x1b[0m"]);
}

#[test]
fn invert_selects_the_line_without_a_coloured_substring() {
    let options = super::Options {
        pattern: "a",
        color: ColorWhen::Always,
        invert: true,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, None, false, b"bb\nca\n", &options);
    assert_eq!(report.output, vec!["bb"]);
}

#[test]
fn color_wraps_only_the_match_not_the_prefix() {
    let options = super::Options {
        pattern: "root",
        color: ColorWhen::Always,
        line_number: true,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, Some("f"), true, b"root\n", &options);
    assert_eq!(report.output, vec!["f:1:\x1b[01;31mroot\x1b[0m"]);
}

#[test]
fn count_and_files_with_matches_ignore_color() {
    let options = super::Options {
        pattern: "x",
        color: ColorWhen::Always,
        count: true,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, Some("a"), true, b"x\nx\n", &options);
    assert_eq!(report.output, vec!["a:2"]);

    let options = super::Options {
        pattern: "x",
        color: ColorWhen::Always,
        files_with_matches: true,
        ..super::Options::default()
    };
    let regex = compile_ok(&options);
    let report = process_ok(&regex, Some("a"), true, b"x\n", &options);
    assert_eq!(report.output, vec!["a"]);
}
