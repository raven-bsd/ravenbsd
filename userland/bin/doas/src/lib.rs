// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure command and policy parsing for the first-party `doas` utility.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

/// Parsed command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options<'a> {
    /// `-n`: fail instead of prompting for a password.
    pub non_interactive: bool,
    /// Command and its arguments.
    pub command: Vec<&'a str>,
}

/// Why a command line was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageError {
    /// Unknown or missing arguments.
    Invalid,
}

/// Parse `doas [-n] command [argument ...]`.
///
/// # Errors
/// Returns [`UsageError`] for a missing command or unknown option.
pub fn parse_args<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Options<'a>, UsageError> {
    let mut non_interactive = false;
    let mut command = Vec::new();
    let mut options = true;
    for argument in args {
        if options && argument == "--" {
            options = false;
            continue;
        }
        if options && argument == "-n" {
            non_interactive = true;
            continue;
        }
        if options && argument.starts_with('-') && argument.len() > 1 {
            return Err(UsageError::Invalid);
        }
        options = false;
        command.push(argument);
    }
    if command.is_empty() {
        return Err(UsageError::Invalid);
    }
    Ok(Options {
        non_interactive,
        command,
    })
}

/// Find a policy rule permitting `user` to run as root.
///
/// The supported policy grammar is a safe subset of doas.conf:
/// `permit [persist] <user> [as <target>]`. A `nopass` rule is deliberately rejected so the
/// built-in policy can never bypass password authentication.
#[must_use]
pub fn permitted(text: &str, user: &str) -> bool {
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.first().copied() != Some("permit") {
            continue;
        }
        if words.iter().any(|word| *word == "nopass") {
            continue;
        }
        let mut index = 1usize;
        if words.get(index).copied() == Some("persist") {
            index += 1;
        }
        let Some(candidate) = words.get(index) else {
            continue;
        };
        index += 1;
        if *candidate != user {
            continue;
        }
        let mut target = "root";
        if words.get(index).copied() == Some("as") {
            let Some(value) = words.get(index + 1) else {
                continue;
            };
            target = value;
            index += 2;
        }
        if index == words.len() && target == "root" {
            return true;
        }
    }
    false
}

/// Format a human-readable rule summary used by diagnostics.
#[must_use]
pub fn usage() -> String {
    String::from("usage: doas [-n] command [argument ...]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_command_options() {
        let options = parse_args(["-n", "id", "-u"]).unwrap();
        assert!(options.non_interactive);
        assert_eq!(options.command, ["id", "-u"]);
        assert_eq!(parse_args(Vec::<&str>::new()), Err(UsageError::Invalid));
        assert_eq!(parse_args(["-x", "id"]), Err(UsageError::Invalid));
    }

    #[test]
    fn policy_requires_explicit_password_rule() {
        assert!(permitted("permit persist raven as root\n", "raven"));
        assert!(permitted("permit raven\n", "raven"));
        assert!(!permitted("permit nopass raven as root\n", "raven"));
        assert!(!permitted("permit root as root\n", "raven"));
        assert!(!permitted("# empty\n", "raven"));
    }
}
