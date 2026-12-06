// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host probe for the K702 PTY test.
//!
//! `userland/bin/grep` is a `no_std` target tool: its host `main` is empty by design,
//! so the PTY test cannot exec the shipped binary on the host. This test-only binary
//! links the same public `raven-grep` library and mirrors the product entry point's
//! environment, file reading and exit status, so the PTY transcript exercises the real
//! `--color=always` parser and renderer.

use std::process::ExitCode;

use raven_grep::{compile, parse, process};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let grep_colors = std::env::var("GREP_COLORS").ok();
    let term = std::env::var("TERM").ok();
    let clicolor = std::env::var("CLICOLOR").ok();
    let mut options = match parse(arguments.iter().map(String::as_str)) {
        Ok(options) => options,
        Err(_) => {
            eprintln!("usage: grep [-i -v -n -l -q -c -E -F] [--color[=WHEN]] pattern [file ...]");
            return ExitCode::from(2);
        }
    };
    options.grep_colors = grep_colors.as_deref();
    options.term_dumb = term.as_deref() == Some("dumb");
    options.no_color = std::env::var_os("NO_COLOR").is_some();
    options.clicolor_zero = clicolor.as_deref() == Some("0");
    if options.files.is_empty() {
        eprintln!("grep: standard input is not available in this image");
        return ExitCode::from(2);
    }
    let regex = match compile(&options) {
        Ok(regex) => regex,
        Err(_) => {
            eprintln!("grep: invalid regular expression");
            return ExitCode::from(2);
        }
    };
    let show_name = options.files.len() > 1;
    let mut matched = false;
    for path in &options.files {
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(error) => {
                eprintln!("grep: {path}: {error}");
                return ExitCode::from(2);
            }
        };
        match process(&regex, Some(path), show_name, &data, &options) {
            Ok(report) => {
                matched |= report.matched;
                for text in report.output {
                    println!("{text}");
                }
            }
            Err(_) => {
                eprintln!("grep: invalid regular expression");
                return ExitCode::from(2);
            }
        }
    }
    if matched {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
