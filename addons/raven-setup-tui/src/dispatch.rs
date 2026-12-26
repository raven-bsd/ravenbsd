// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Command routing for the public `raven` executable.

/// Top-level command selected from argv.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Launch the existing interactive administration centre.
    Setup(Vec<String>),
    /// Run the deterministic service administration commands.
    Service(Vec<String>),
    /// Show concise top-level help.
    Help,
}

/// Parse the arguments after argv[0].
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Ok(Command::Help);
    };
    let rest: Vec<String> = args.collect();
    match first.as_str() {
        "setup" => Ok(Command::Setup(rest)),
        "service" => Ok(Command::Service(rest)),
        "help" | "-h" | "--help" => Ok(Command::Help),
        other => Err(format!("unknown command `{other}`")),
    }
}

/// Stable top-level usage text.
pub fn usage() -> &'static str {
    "\
raven — RavenBSD administration utility

usage:
  raven setup [OPTIONS]
  raven service <command> [ARGS] [--json] [--dry-run] [--yes]

commands:
  setup     launch the interactive administration centre
  service   manage services: list, status <name>, describe <name>,
            start|stop|restart|enable|disable <name>

run `raven setup --help` for setup options
"
}

#[cfg(test)]
#[path = "dispatch_ut.rs"]
mod tests;
