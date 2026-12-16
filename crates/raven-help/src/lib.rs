// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Extended `--help` catalog and semantic renderer for RavenBSD first-party commands.
//!
//! The catalog is embedded text, parsed on demand. Rendering is pure: callers pass the palette,
//! colour depth and colour decision, so the same output is host-testable and works in both the
//! no_std runtime and the libc/OpenSSL add-on binaries. Third-party commands are deliberately
//! absent; their upstream help output is never intercepted.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use raven_theme::{Decision, paint};
pub use raven_theme::{Depth, Palette, Role};

/// The embedded catalog.
const CATALOG: &str = include_str!("catalog.txt");

/// One documented option, argument, or subcommand line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelpEntry {
    /// Left-hand syntax text (for example `-O FILE`).
    pub syntax: String,
    /// Right-hand description.
    pub description: String,
}

/// One extended help page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelpSpec {
    /// Invocation key (`cat`, `dtrace capture`, ...).
    pub name: String,
    /// One-line summary.
    pub summary: String,
    /// Usage/synopsis text without the `Usage:` label.
    pub usage: String,
    /// Paragraphs of description.
    pub description: Vec<String>,
    /// Options.
    pub options: Vec<HelpEntry>,
    /// Positional arguments or subcommands.
    pub arguments: Vec<HelpEntry>,
    /// Examples (without the shell prompt).
    pub examples: Vec<String>,
    /// See-also text.
    pub see_also: Vec<String>,
}

impl HelpSpec {
    fn empty(name: &str) -> Self {
        Self {
            name: String::from(name),
            summary: String::new(),
            usage: String::from(name),
            description: Vec::new(),
            options: Vec::new(),
            arguments: Vec::new(),
            examples: Vec::new(),
            see_also: Vec::new(),
        }
    }

    fn finish(&mut self) {
        if self.summary.is_empty() {
            self.summary = format!("{} command", self.name);
        }
        if !self
            .options
            .iter()
            .any(|entry| entry.syntax.contains("--help"))
        {
            self.options.push(HelpEntry {
                syntax: String::from("--help"),
                description: String::from("Show this extended help and exit"),
            });
        }
    }
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.strip_prefix(key)
        .and_then(|rest| rest.strip_prefix(':'))
        .map(str::trim)
}

fn parse_entry(text: &str) -> Option<HelpEntry> {
    let (syntax, description) = text.split_once('|')?;
    Some(HelpEntry {
        syntax: String::from(syntax.trim()),
        description: String::from(description.trim()),
    })
}

fn parse_spec(name: &str, lines: &[&'static str]) -> HelpSpec {
    let mut spec = HelpSpec::empty(name);
    for line in lines {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(value) = field(line, "summary") {
            spec.summary = String::from(value);
        } else if let Some(value) = field(line, "usage") {
            spec.usage = String::from(value);
        } else if let Some(value) = field(line, "description") {
            spec.description.push(String::from(value));
        } else if let Some(value) = field(line, "option") {
            if let Some(entry) = parse_entry(value) {
                spec.options.push(entry);
            }
        } else if let Some(value) = field(line, "argument") {
            if let Some(entry) = parse_entry(value) {
                spec.arguments.push(entry);
            }
        } else if let Some(value) = field(line, "subcommand") {
            if let Some(entry) = parse_entry(value) {
                spec.arguments.push(entry);
            }
        } else if let Some(value) = field(line, "example") {
            spec.examples.push(String::from(value));
        } else if let Some(value) = field(line, "see") {
            spec.see_also.push(String::from(value));
        }
    }
    spec.finish();
    spec
}

/// Look up one invocation key. Returns `None` for commands that are not first-party Raven tools.
#[must_use]
pub fn lookup(name: &str) -> Option<HelpSpec> {
    let mut current: Option<&str> = None;
    let mut lines: Vec<&'static str> = Vec::new();
    for line in CATALOG.lines() {
        let trimmed = line.trim();
        if let Some(inner) = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            if current == Some(name) {
                let mut spec = parse_spec(name, &lines);
                if !spec
                    .options
                    .iter()
                    .any(|entry| entry.syntax.contains("--help"))
                {
                    spec.finish();
                }
                return Some(spec);
            }
            current = Some(inner);
            lines.clear();
        } else if current.is_some() {
            lines.push(line.trim_end());
        }
    }
    if current == Some(name) {
        return Some(parse_spec(name, &lines));
    }
    None
}

/// Every catalog key (used by completeness tests).
#[must_use]
pub fn entries() -> Vec<&'static str> {
    let mut out = Vec::new();
    for line in CATALOG.lines() {
        let trimmed = line.trim();
        if let Some(inner) = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            && !inner.is_empty()
            && !out.contains(&inner)
        {
            out.push(inner);
        }
    }
    out
}

/// True when `argv` (without argv[0]) requests long `--help` before `--`.
#[must_use]
pub fn wants_help(argv: &[&str]) -> bool {
    for argument in argv {
        if *argument == "--" {
            return false;
        }
        if *argument == "--help" {
            return true;
        }
    }
    false
}

/// Choose the catalog key from the command name and positional tokens before `--help`.
///
/// For example `dtrace capture --help` resolves `dtrace capture`, while `dtrace --help` resolves
/// `dtrace`. Unknown commands return `None`, which leaves upstream command behavior untouched.
#[must_use]
pub fn invocation(name: &str, argv: &[&str]) -> Option<HelpSpec> {
    if !wants_help(argv) {
        return None;
    }
    let mut tokens: Vec<&str> = Vec::new();
    for argument in argv {
        if *argument == "--" || *argument == "--help" {
            break;
        }
        if argument.starts_with('-') || argument.contains('=') {
            continue;
        }
        tokens.push(argument);
        if tokens.len() >= 2 {
            break;
        }
    }
    if !tokens.is_empty() {
        let mut key = String::from(name);
        for token in &tokens {
            key.push(' ');
            key.push_str(token);
            if let Some(spec) = lookup(&key) {
                return Some(spec);
            }
        }
    }
    lookup(name)
}

/// Parse a `--color=auto|always|never` or `--color VALUE` option from the invocation.
#[must_use]
pub fn color_policy(argv: &[&str]) -> Decision {
    let mut index = 0usize;
    while index < argv.len() {
        let argument = argv[index];
        if argument == "--" {
            break;
        }
        if argument == "--color" {
            if let Some(value) = argv.get(index + 1)
                && let Some(policy) = Decision::parse(value)
            {
                return policy;
            }
        } else if let Some(value) = argument.strip_prefix("--color=")
            && let Some(policy) = Decision::parse(value)
        {
            return policy;
        }
        index += 1;
    }
    Decision::Auto
}

/// Resolve the colour decision from the parsed policy and environment signals.
#[must_use]
pub fn color_enabled(policy: Decision, is_tty: bool, no_color: bool, term_dumb: bool) -> bool {
    policy.enabled(is_tty, no_color, term_dumb, false)
}

/// Resolve the palette from an optional `RAVEN_PALETTE` environment value.
#[must_use]
pub fn palette_from_env(value: Option<&str>) -> Palette {
    value.and_then(Palette::from_env_spec).unwrap_or_default()
}

/// Render one help page. Color escapes appear only when `enabled` is true.
#[must_use]
pub fn render(spec: &HelpSpec, palette: &Palette, depth: Depth, enabled: bool) -> String {
    let mut out = String::new();
    let heading = |role: Role, text: &str| paint(role, text, palette, depth, enabled);
    out.push_str(&heading(Role::Accent, &spec.name));
    if !spec.summary.is_empty() {
        out.push_str(" - ");
        out.push_str(&heading(Role::Info, &spec.summary));
    }
    out.push_str("\n\n");
    out.push_str(&heading(Role::Keyword, "Usage:"));
    out.push(' ');
    out.push_str(&heading(Role::Accent, &spec.usage));
    out.push_str("\n\n");
    if !spec.description.is_empty() {
        out.push_str(&heading(Role::Keyword, "Description:"));
        out.push('\n');
        for paragraph in &spec.description {
            for line in wrap(paragraph, 78) {
                out.push_str("  ");
                out.push_str(&line);
                out.push('\n');
            }
            out.push('\n');
        }
    }
    if !spec.options.is_empty() {
        out.push_str(&heading(Role::Keyword, "Options:"));
        out.push('\n');
        let width = spec
            .options
            .iter()
            .map(|entry| entry.syntax.len())
            .max()
            .unwrap_or(0)
            .min(28);
        for entry in &spec.options {
            out.push_str("  ");
            out.push_str(&heading(Role::Accent, &entry.syntax));
            let pad = width.saturating_sub(entry.syntax.len()) + 2;
            for _ in 0..pad {
                out.push(' ');
            }
            out.push_str(&entry.description);
            out.push('\n');
        }
        out.push('\n');
    }
    if !spec.arguments.is_empty() {
        out.push_str(&heading(Role::Keyword, "Arguments:"));
        out.push('\n');
        let width = spec
            .arguments
            .iter()
            .map(|entry| entry.syntax.len())
            .max()
            .unwrap_or(0)
            .min(28);
        for entry in &spec.arguments {
            out.push_str("  ");
            out.push_str(&heading(Role::String, &entry.syntax));
            let pad = width.saturating_sub(entry.syntax.len()) + 2;
            for _ in 0..pad {
                out.push(' ');
            }
            out.push_str(&entry.description);
            out.push('\n');
        }
        out.push('\n');
    }
    if !spec.examples.is_empty() {
        out.push_str(&heading(Role::Keyword, "Examples:"));
        out.push('\n');
        for example in &spec.examples {
            out.push_str("  ");
            out.push_str(&heading(Role::String, &format!("$ {example}")));
            out.push('\n');
        }
        out.push('\n');
    }
    if !spec.see_also.is_empty() {
        out.push_str(&heading(Role::Keyword, "See also:"));
        out.push('\n');
        for line in &spec.see_also {
            out.push_str("  ");
            out.push_str(&heading(Role::Info, line));
            out.push('\n');
        }
    }
    out
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.len() + 1 + word.len() <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(core::mem::take(&mut current));
            current.push_str(word);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_first_party_command_has_extended_help() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut checked = 0usize;
        for entry in std::fs::read_dir(root.join("userland/bin")).expect("userland/bin") {
            let path = entry.expect("entry").path();
            if !path.join("Cargo.toml").is_file() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .expect("command name");
            let spec = lookup(name).unwrap_or_else(|| panic!("missing extended help for {name}"));
            assert!(!spec.summary.is_empty(), "{name}: summary");
            assert!(!spec.usage.is_empty(), "{name}: usage");
            assert!(!spec.description.is_empty(), "{name}: description");
            assert!(
                spec.options
                    .iter()
                    .any(|option| option.syntax.contains("--help")),
                "{name}: --help option"
            );
            checked += 1;
        }
        assert!(
            checked >= 100,
            "only checked {checked} first-party commands"
        );
    }

    #[test]
    fn catalog_contains_key_commands() {
        for name in [
            "cat",
            "dtrace",
            "dtrace capture",
            "ps",
            "wget",
            "more",
            "less",
            "which",
            "doas",
        ] {
            assert!(lookup(name).is_some(), "missing catalog entry {name}");
        }
    }

    #[test]
    fn help_detection_is_before_double_dash() {
        assert!(wants_help(&["--help"]));
        assert!(wants_help(&["-x", "--help"]));
        assert!(!wants_help(&["--", "--help"]));
        assert!(!wants_help(&["-h"]));
    }

    #[test]
    fn render_is_plain_without_color_and_paints_with_color() {
        let spec = lookup("cat").expect("cat");
        let palette = Palette::raven_violet();
        let plain = render(&spec, &palette, Depth::Ansi256, false);
        let colored = render(&spec, &palette, Depth::Ansi256, true);
        assert!(plain.starts_with("cat - "));
        assert!(plain.contains("Usage: "));
        assert!(plain.contains("Options:\n"));
        assert!(!plain.contains('\x1b'));
        assert!(colored.contains("\x1b[38;5;"));
        assert_eq!(strip_ansi(&colored), plain);
    }

    #[test]
    fn color_policy_is_parsed_from_help_invocation() {
        assert_eq!(
            color_policy(&["--color=always", "--help"]),
            Decision::Always
        );
        assert_eq!(
            color_policy(&["--color", "never", "--help"]),
            Decision::Never
        );
        assert_eq!(color_policy(&["--help"]), Decision::Auto);
    }

    fn strip_ansi(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(character) = chars.next() {
            if character == '\x1b' {
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(character);
            }
        }
        out
    }
}
