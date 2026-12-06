// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure pattern selection and argument handling for `grep`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use raven_libc_regex::consts::{
    REG_EXTENDED, REG_ICASE, REG_NOMATCH, REG_NOSPEC, REG_NOTBOL, REG_STARTEND,
};
use raven_libc_regex::locale::ByteLocale;
use raven_libc_regex::{RegError, RegMatch, Regex, regcomp, regexec};

/// The requested `--color`/`--colour` policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorWhen {
    /// `--color=never`: no ANSI escapes. This is the default.
    #[default]
    Never,
    /// `--color=auto`: ANSI only when the terminal policy allows it.
    Auto,
    /// `--color=always` or a bare `--color`: always emit ANSI.
    Always,
}

impl ColorWhen {
    /// Parse an explicit `--color=WHEN` value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }
}

/// Parsed command line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options<'a> {
    /// Pattern.
    pub pattern: &'a str,
    /// Input files.
    pub files: Vec<&'a str>,
    /// `-i`.
    pub ignore_case: bool,
    /// `-v`.
    pub invert: bool,
    /// `-n`.
    pub line_number: bool,
    /// `-l`.
    pub files_with_matches: bool,
    /// `-q`.
    pub quiet: bool,
    /// `-c`.
    pub count: bool,
    /// `-E`.
    pub extended: bool,
    /// `-F`.
    pub fixed: bool,
    /// `--color`/`--colour` policy.
    pub color: ColorWhen,
    /// `GREP_COLORS`; its `ms` field selects the match SGR.
    pub grep_colors: Option<&'a str>,
    /// Whether the output is a terminal, for `--color=auto`.
    pub is_tty: bool,
    /// `NO_COLOR` is set, for `--color=auto`.
    pub no_color: bool,
    /// `TERM=dumb`, for `--color=auto`.
    pub term_dumb: bool,
    /// `CLICOLOR=0`, for `--color=auto`.
    pub clicolor_zero: bool,
}

/// Why an argument list is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageError {
    /// An unknown short option.
    UnknownOption(char),
    /// No pattern was supplied.
    MissingPattern,
    /// `--color` was given a WHEN outside `auto`, `always` and `never`.
    InvalidColorWhen,
}

/// Parse `grep [-i -v -n -l -q -c -E -F] [--color[=WHEN]] pattern [file ...]`.
pub fn parse<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Options<'a>, UsageError> {
    let mut options = Options::default();
    let mut parse_options = true;
    let mut pattern = None;
    for argument in args {
        if parse_options && argument == "--" {
            parse_options = false;
            continue;
        }
        if parse_options
            && argument.len() > 2
            && let Some(long) = argument.strip_prefix("--")
        {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            if name == "color" || name == "colour" {
                options.color = match value {
                    Some(text) => ColorWhen::parse(text).ok_or(UsageError::InvalidColorWhen)?,
                    None => ColorWhen::Always,
                };
                continue;
            }
        }
        if parse_options && argument.len() > 1 && argument.starts_with('-') {
            for option in argument.chars().skip(1) {
                match option {
                    'i' => options.ignore_case = true,
                    'v' => options.invert = true,
                    'n' => options.line_number = true,
                    'l' => options.files_with_matches = true,
                    'q' => options.quiet = true,
                    'c' => options.count = true,
                    'E' => options.extended = true,
                    'F' => options.fixed = true,
                    other => return Err(UsageError::UnknownOption(other)),
                }
            }
            continue;
        }
        if pattern.is_none() {
            pattern = Some(argument);
        } else {
            options.files.push(argument);
        }
    }
    let pattern = pattern.ok_or(UsageError::MissingPattern)?;
    options.pattern = pattern;
    Ok(options)
}

/// Compile the pattern with the requested POSIX flags.
pub fn compile(options: &Options<'_>) -> Result<Regex, RegError> {
    let mut flags = 0;
    if options.extended {
        flags |= REG_EXTENDED;
    }
    if options.ignore_case {
        flags |= REG_ICASE;
    }
    if options.fixed {
        flags |= REG_NOSPEC;
    }
    regcomp(options.pattern.as_bytes(), flags, &ByteLocale)
}

/// Whether ANSI escapes may be emitted.
///
/// `Always` overrides the environment; `Auto` follows the same policy as
/// `userland/bin/man/src/lib.rs` (`is_tty`, `NO_COLOR`, `TERM=dumb`) plus `CLICOLOR=0`.
#[must_use]
pub const fn color_enabled(
    when: ColorWhen,
    is_tty: bool,
    no_color: bool,
    term_dumb: bool,
    clicolor_zero: bool,
) -> bool {
    match when {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => is_tty && !no_color && !term_dumb && !clicolor_zero,
    }
}

/// The `ms` SGR sequence from `GREP_COLORS`, defaulting to GNU grep's `01;31`.
fn match_sgr(grep_colors: Option<&str>) -> &str {
    const DEFAULT: &str = "01;31";
    grep_colors
        .into_iter()
        .flat_map(|spec| spec.split(':'))
        .filter_map(|field| field.strip_prefix("ms="))
        .rfind(|value| !value.is_empty())
        .unwrap_or(DEFAULT)
}

/// Render one selected line with every match wrapped in the `ms` SGR.
fn render_line(regex: &Regex, line: &[u8], sgr: &str) -> Result<String, RegError> {
    let mut out: Vec<u8> = Vec::with_capacity(line.len());
    let mut copied = 0;
    let mut start = 0;
    while start <= line.len() {
        let mut pmatch = [RegMatch {
            rm_so: start as i64,
            rm_eo: line.len() as i64,
        }];
        let flags = if start == 0 {
            REG_STARTEND
        } else {
            REG_STARTEND | REG_NOTBOL
        };
        match regexec(regex, line, &mut pmatch, flags, &ByteLocale) {
            Ok(()) => {}
            Err(error) if error.0 == REG_NOMATCH => break,
            Err(error) => return Err(error),
        }
        let begin = usize::try_from(pmatch[0].rm_so)
            .unwrap_or(line.len())
            .min(line.len());
        let end = usize::try_from(pmatch[0].rm_eo)
            .unwrap_or(line.len())
            .min(line.len());
        if begin >= end {
            // A zero-length match has nothing to wrap; advance one byte so a
            // pattern such as `x*` cannot spin on the same offset.
            start = end.saturating_add(1);
            continue;
        }
        out.extend_from_slice(&line[copied..begin]);
        out.extend_from_slice(b"\x1b[");
        out.extend_from_slice(sgr.as_bytes());
        out.push(b'm');
        out.extend_from_slice(&line[begin..end]);
        out.extend_from_slice(b"\x1b[0m");
        copied = end;
        start = end;
    }
    out.extend_from_slice(&line[copied..]);
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// What one input produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// At least one line matched (after inversion).
    pub matched: bool,
    /// Number of selected lines.
    pub count: usize,
    /// Rendered output lines.
    pub output: Vec<String>,
}

/// Process one input buffer. `show_name` prefixes normal/count output with `name`.
pub fn process(
    regex: &Regex,
    name: Option<&str>,
    show_name: bool,
    data: &[u8],
    options: &Options<'_>,
) -> Result<Report, RegError> {
    let mut lines: Vec<&[u8]> = if data.is_empty() {
        Vec::new()
    } else {
        data.split(|byte| *byte == b'\n').collect()
    };
    if data.ends_with(b"\n") {
        lines.pop();
    }
    let prefix = match (show_name, name) {
        (true, Some(name)) => format!("{name}:"),
        _ => String::new(),
    };
    let color = color_enabled(
        options.color,
        options.is_tty,
        options.no_color,
        options.term_dumb,
        options.clicolor_zero,
    );
    let sgr = match_sgr(options.grep_colors);
    let mut report = Report {
        matched: false,
        count: 0,
        output: Vec::new(),
    };
    for (index, line) in lines.iter().enumerate() {
        let found = match regexec(regex, line, &mut [], 0, &ByteLocale) {
            Ok(()) => true,
            Err(error) if error.0 == REG_NOMATCH => false,
            Err(error) => return Err(error),
        };
        let selected = if options.invert { !found } else { found };
        if !selected {
            continue;
        }
        report.matched = true;
        report.count = report.count.saturating_add(1);
        if options.quiet || options.files_with_matches {
            break;
        }
        if options.count {
            continue;
        }
        let mut text = String::new();
        if show_name {
            text.push_str(&prefix);
        }
        if options.line_number {
            text.push_str(&format!("{}:", index.saturating_add(1)));
        }
        if color && !options.invert {
            text.push_str(&render_line(regex, line, sgr)?);
        } else {
            text.push_str(&String::from_utf8_lossy(line));
        }
        report.output.push(text);
    }
    if options.count {
        let mut text = String::new();
        if show_name {
            text.push_str(&prefix);
        }
        text.push_str(&report.count.to_string());
        report.output.push(text);
    } else if options.files_with_matches
        && report.matched
        && let Some(name) = name
    {
        report.output.push(name.to_string());
    }
    Ok(report)
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
