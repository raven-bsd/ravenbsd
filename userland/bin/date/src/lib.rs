// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure argument parsing and formatting for `date`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use core::fmt;

/// What the command line asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Print current wall time.
    Print,
    /// Check the clock against the kernel.
    Selftest,
}

/// The command line was not a valid `date` invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsageError;

impl fmt::Display for UsageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("usage: date | date --selftest")
    }
}

/// Parse the arguments after `argv[0]`.
pub fn parse_args<'a>(args: impl Iterator<Item = &'a str>) -> Result<Action, UsageError> {
    let mut action = Action::Print;
    let mut seen = false;
    for argument in args {
        if seen || (argument != "--selftest" && argument != "--") {
            return Err(UsageError);
        }
        if argument == "--selftest" {
            action = Action::Selftest;
        }
        seen = true;
    }
    Ok(action)
}

/// Write a monotonic uptime sample.
pub fn format_uptime(seconds: u64, out: &mut impl fmt::Write) -> fmt::Result {
    write!(out, "up {seconds}s")
}

/// Write an ISO-style UTC timestamp using the BSD calendar conversion shared with libc.
pub fn format_utc(seconds: i64, out: &mut impl fmt::Write) -> fmt::Result {
    let t = raven_libc_time::tz::convert::gmtime_r(seconds).map_err(|_| fmt::Error)?;
    write!(
        out,
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        i64::from(t.tm_year) + 1900,
        t.tm_mon + 1,
        t.tm_mday,
        t.tm_hour,
        t.tm_min,
        t.tm_sec
    )
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
