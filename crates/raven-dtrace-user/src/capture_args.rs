// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Strict argument parsing for V1 capture and offline reports.

/// A root-controlled capture target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    /// Kernel PID and optional direct children.
    Pid(u64, bool),
    /// Canonical scheme role code.
    Service(u8),
}

/// V1 subcommand, borrowing only the offline input filename.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command<'a> {
    /// Live metadata-only capture, always exported to serial.
    Capture(Selection, u8),
    /// Offline input and optional root display filter.
    Report(&'a str, Option<u64>),
    /// V1 help; no kernel operation.
    Help,
}

/// Invalid or contradictory command arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage;

/// Parse arguments starting with the new subcommand.
pub fn parse<'a>(args: &[&'a str]) -> Result<Command<'a>, Usage> {
    match args {
        ["capture", "--help"] => Ok(Command::Help),
        ["report", path] if !path.is_empty() && !path.starts_with('-') => {
            Ok(Command::Report(path, None))
        }
        ["report", path, "--root", root] if !path.is_empty() && !path.starts_with('-') => {
            Ok(Command::Report(path, Some(nonzero(root)?)))
        }
        ["capture", rest @ ..] => capture(rest),
        _ => Err(Usage),
    }
}

fn nonzero(text: &str) -> Result<u64, Usage> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Usage);
    }
    text.parse::<u64>().ok().filter(|n| *n != 0).ok_or(Usage)
}

fn capture(args: &[&str]) -> Result<Command<'static>, Usage> {
    let mut target = None;
    let mut seconds = None;
    let mut follow = false;
    let mut serial = false;
    let mut args = args.iter().copied();
    while let Some(option) = args.next() {
        match option {
            "--pid" if target.is_none() => {
                target = Some(Selection::Pid(nonzero(args.next().ok_or(Usage)?)?, false));
            }
            "--service" if target.is_none() => {
                let role = match args.next() {
                    Some("file") => 1,
                    Some("ufs") => 2,
                    Some("block") => 3,
                    Some("disk") => 4,
                    Some("initfs") => 5,
                    _ => return Err(Usage),
                };
                target = Some(Selection::Service(role));
            }
            "--seconds" if seconds.is_none() => {
                let value = nonzero(args.next().ok_or(Usage)?)?;
                seconds = Some(u8::try_from(value).ok().filter(|n| *n <= 60).ok_or(Usage)?);
            }
            "--follow" if !follow => follow = true,
            "--serial" if !serial => serial = true,
            _ => return Err(Usage),
        }
    }
    let target = match target.ok_or(Usage)? {
        Selection::Pid(pid, _) => Selection::Pid(pid, follow),
        Selection::Service(role) if !follow => Selection::Service(role),
        _ => return Err(Usage),
    };
    Ok(Command::Capture(target, seconds.unwrap_or(10)))
}

#[cfg(test)]
#[path = "capture_args_ut.rs"]
mod tests;
