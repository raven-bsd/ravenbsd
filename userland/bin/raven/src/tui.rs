// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The binary-side guard for the interactive `raven config` TUI.
//!
//! The library config command keeps the scriptable `check|show|get` surface. Only the binary
//! opens the TUI, and only for a TTY with no subcommand and no machine-readable flag.

use std::ffi::OsString;
use std::io::Write;

/// The accepted interactive invocation.
pub(crate) struct Request {
    pub(crate) dry_run: bool,
    pub(crate) color: bool,
}

/// Return a request when `args` is an interactive `raven config` invocation.
pub(crate) fn request(args: &[OsString], is_tty: bool) -> Option<Request> {
    if !is_tty {
        return None;
    }
    let mut positional = Vec::new();
    let mut dry_run = false;
    let mut machine = false;
    let mut help = false;
    let mut color_never = false;
    let mut color_always = false;
    let mut index = 0;
    while index < args.len() {
        let text = args[index].to_string_lossy();
        match text.as_ref() {
            "--json" | "--quiet" => machine = true,
            "--verbose" | "--yes" => {}
            "--dry-run" => dry_run = true,
            "-h" | "--help" | "-V" | "--version" => help = true,
            "--color" => {
                let value = args.get(index + 1)?.to_string_lossy();
                match value.as_ref() {
                    "never" => color_never = true,
                    "always" => color_always = true,
                    "auto" => {}
                    _ => return None,
                }
                index += 2;
                continue;
            }
            other if other.starts_with("--color=") => match &other["--color=".len()..] {
                "never" => color_never = true,
                "always" => color_always = true,
                "auto" => {}
                _ => return None,
            },
            other if other.starts_with('-') => return None,
            other => positional.push(other.to_string()),
        }
        index += 1;
    }
    if machine || help || positional.len() != 1 || positional[0] != "config" {
        return None;
    }
    let no_color = std::env::var_os("NO_COLOR").is_some()
        || std::env::var_os("TERM").is_some_and(|value| value.to_str() == Some("dumb"));
    let color = if color_never {
        false
    } else if color_always {
        true
    } else {
        is_tty && !no_color
    };
    Some(Request { dry_run, color })
}

/// Run the TUI and map its outcome to a process exit code.
pub(crate) fn run<W: Write>(writer: &mut W, request: &Request) -> i32 {
    let options = raven_tui::Options {
        dry_run: request.dry_run,
        color: request.color,
        width: {
            #[cfg(target_os = "ravenbsd")]
            {
                raven_tty::terminal_columns(1).map_or(80, |columns| columns.clamp(60, 120))
            }
            #[cfg(not(target_os = "ravenbsd"))]
            {
                100
            }
        },
    };
    // The TUI uses the invoking session's standard streams only. It never opens the physical
    // console scheme: on a login session the PTY slave is already stdin/stdout/stderr, and on
    // SSH the SSH PTY is the session terminal. A scripted/non-TTY invocation keeps the canonical
    // line parser and never enters terminal raw mode.
    #[cfg(target_os = "ravenbsd")]
    let termios = if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        match raven_tty::RawMode::enable_tui(0) {
            Ok(guard) => Some(guard),
            Err(error) => {
                let _ = writeln!(writer, "raven config: termios raw mode: {error}");
                return 1;
            }
        }
    } else {
        None
    };
    #[cfg(not(target_os = "ravenbsd"))]
    let _termios = ();

    // The default root is the live `/etc`. The qtest sets a writable ramfs root because the
    // admin-test initfs is read-only; the release/UFS profile does not need the override.
    let root = std::env::var_os("RAVEN_CONFIG_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    #[cfg(target_os = "ravenbsd")]
    let outcome = {
        let mut input = std::io::stdin();
        raven_tui::run_with_wait(&root, options, &mut input, writer, &mut || {
            raven_tty::wait_readable(0, 30)
        })
    };
    #[cfg(not(target_os = "ravenbsd"))]
    let outcome = {
        let mut input = std::io::stdin();
        raven_tui::run(&root, options, &mut input, writer)
    };
    #[cfg(target_os = "ravenbsd")]
    drop(termios);
    match outcome {
        Ok(raven_tui::Outcome::Saved(_))
        | Ok(raven_tui::Outcome::DryRun(_))
        | Ok(raven_tui::Outcome::Cancelled) => 0,
        Ok(raven_tui::Outcome::Error(error)) => {
            let _ = writeln!(writer, "raven config: error: {error}");
            1
        }
        Err(error) => {
            let _ = writeln!(writer, "raven config: error: {error}");
            1
        }
    }
}

#[cfg(test)]
#[path = "tui_ut.rs"]
mod tests;
