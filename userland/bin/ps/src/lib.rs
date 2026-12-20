// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure argument parsing and `svc:` status formatting for `ps`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::string::String;
use core::fmt;

use raven_output::{JsonWriter, Record};

/// What the command line asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// List the original Raven process table (default, `ps -ef`).
    Process,
    /// List the BSD user-oriented process table (`ps aux`, `ps uax`).
    Aux,
    /// List the services.
    List,
    /// List the services as NDJSON process records.
    ListJson,
    /// List POSIX process fields from the kernel registry.
    Posix,
    /// List the POSIX process fields plus the kernel diagnostic words.
    PosixDiag,
    /// Show sampled wait reasons for sleeping processes.
    Wait,
    /// Check the `svc:` server against the kernel.
    Selftest,
}

/// The command line was not a valid `ps` invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsageError;

impl fmt::Display for UsageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "usage: ps [aux | uax | -ef | -e | --wait | --diag | --services | --json | --selftest]",
        )
    }
}

/// The status line was not one of the documented states or fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusError;

impl fmt::Display for StatusError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bad service status line")
    }
}

const STATES: [&str; 6] = [
    "stopped",
    "starting",
    "running",
    "restarting",
    "failed",
    "gave-up",
];

/// Parse the arguments after `argv[0]`.
///
/// `--json` and `--selftest` are mutually exclusive; `--` ends option parsing. A positional
/// argument, a repeated flag or an unknown flag is a usage error.
pub fn parse_args<'a>(args: impl Iterator<Item = &'a str>) -> Result<Action, UsageError> {
    let mut args = args.peekable();
    if args.peek() == Some(&"--wait") {
        args.next();
        return match (args.next(), args.next()) {
            (None | Some("--"), None) => Ok(Action::Wait),
            _ => Err(UsageError),
        };
    }
    if matches!(args.peek(), Some(&("aux" | "uax" | "-aux" | "-uax"))) {
        args.next();
        return match (args.next(), args.next()) {
            (None | Some("--"), None) => Ok(Action::Aux),
            _ => Err(UsageError),
        };
    }
    let mut json = false;
    let mut selftest = false;
    let mut posix = false;
    let mut process = false;
    let mut diag = false;
    let mut services = false;
    let mut ended = false;
    for argument in args {
        if ended {
            return Err(UsageError);
        }
        match argument {
            "--" => ended = true,
            "--json" if !json && !selftest && !posix && !process && !diag && !services => {
                json = true;
            }
            "--selftest" if !selftest && !json && !posix && !process && !diag && !services => {
                selftest = true;
            }
            "-e" | "--all" | "--posix"
                if !posix && !process && !diag && !json && !selftest && !services =>
            {
                posix = true;
            }
            "-ef" | "--processes"
                if !process && !posix && !diag && !json && !selftest && !services =>
            {
                process = true;
            }
            "--diag" if !diag && !json && !selftest && !process && !services => diag = true,
            "--services" if !services && !json && !selftest && !posix && !process && !diag => {
                services = true;
            }
            _ => return Err(UsageError),
        }
    }
    Ok(if diag {
        Action::PosixDiag
    } else if process {
        Action::Process
    } else if posix {
        Action::Posix
    } else if json {
        Action::ListJson
    } else if selftest {
        Action::Selftest
    } else if services {
        Action::List
    } else {
        Action::Process
    })
}

/// One parsed `svc:` status record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// Service name.
    pub name: String,
    /// One of the documented states.
    pub state: String,
    /// Service process handle, or zero when no process is running.
    pub handle: u32,
    /// Restart count.
    pub restarts: u32,
}

/// Parse `<name> <state> <handle> <restarts>`.
pub fn parse_status(line: &str) -> Result<Status, StatusError> {
    let mut fields = line.split_whitespace();
    let name = fields.next().ok_or(StatusError)?;
    let state = fields.next().ok_or(StatusError)?;
    let handle = fields.next().ok_or(StatusError)?;
    let restarts = fields.next().ok_or(StatusError)?;
    if fields.next().is_some() || !STATES.contains(&state) {
        return Err(StatusError);
    }
    let handle = handle.parse::<u32>().map_err(|_| StatusError)?;
    let restarts = restarts.parse::<u32>().map_err(|_| StatusError)?;
    Ok(Status {
        name: String::from(name),
        state: String::from(state),
        handle,
        restarts,
    })
}

/// Format one parsed status line as `NAME STATE RESTARTS`.
pub fn format_status(line: &str, out: &mut impl fmt::Write) -> Result<(), StatusError> {
    let status = parse_status(line)?;
    writeln!(out, "{} {} {}", status.name, status.state, status.restarts).map_err(|_| StatusError)
}

/// One POSIX process-table row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessRow {
    /// Process id.
    pub pid: i32,
    /// Parent process id.
    pub ppid: i32,
    /// Real user id.
    pub uid: u32,
    /// Real group id.
    pub gid: u32,
    /// Command name; `?` when the kernel registry has no path source.
    pub cmd: String,
}

/// Format the POSIX table header.
pub fn format_posix_header(out: &mut impl fmt::Write) -> fmt::Result {
    writeln!(out, "PID PPID UID GID CMD")
}

/// Format one POSIX table row as space-separated fields.
pub fn format_posix_row(row: &ProcessRow, out: &mut impl fmt::Write) -> fmt::Result {
    writeln!(
        out,
        "{} {} {} {} {}",
        row.pid, row.ppid, row.uid, row.gid, row.cmd
    )
}

/// One extended process-table row used by the default view and `ps -ef`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtendedRow {
    /// Resolved user name, or the numeric uid when no account record exists.
    pub user: String,
    /// Process id.
    pub pid: i32,
    /// Parent process id.
    pub ppid: i32,
    /// Process group id.
    pub pgid: i32,
    /// Session id.
    pub sid: i32,
    /// One-letter state (R runnable, S sleeping/blocked, I created, Z exited).
    pub state: char,
    /// Command name.
    pub cmd: String,
}

/// Format the extended process-table header.
pub fn format_extended_header(out: &mut impl fmt::Write) -> fmt::Result {
    writeln!(out, "USER PID PPID PGID SID STAT COMMAND")
}

/// Format one extended process-table row.
pub fn format_extended_row(row: &ExtendedRow, out: &mut impl fmt::Write) -> fmt::Result {
    writeln!(
        out,
        "{} {} {} {} {} {} {}",
        row.user, row.pid, row.ppid, row.pgid, row.sid, row.state, row.cmd
    )
}

/// One row of the Linux procps BSD-user format, with unrounded source counters.
pub struct AuxRow<'a> {
    /// Effective user name or numeric uid.
    pub user: &'a str,
    /// Process ID.
    pub pid: u32,
    /// Current monotonic timestamp since boot.
    pub uptime_ns: u64,
    /// Monotonic timestamp at process creation.
    pub start_ns: u64,
    /// Cumulative user plus system CPU time.
    pub cpu_ns: u64,
    /// Resident memory in bytes.
    pub resident_bytes: u64,
    /// Virtual size in bytes.
    pub virtual_bytes: u64,
    /// Managed physical memory in bytes.
    pub total_memory_bytes: u64,
    /// Controlling terminal name or `?` when unavailable.
    pub tty: &'a str,
    /// State letter plus available BSD state modifiers.
    pub state: &'a str,
    /// Formatted wall-clock start time.
    pub start: &'a str,
    /// Command and arguments, as recorded by the process registry.
    pub command: &'a str,
}

/// Format the BSD-user header used by Linux procps.
pub fn format_aux_header(out: &mut impl fmt::Write) -> fmt::Result {
    writeln!(
        out,
        "USER         PID %CPU %MEM    VSZ   RSS TTY      STAT START   TIME COMMAND"
    )
}

/// Format lifetime percentage, KiB, and CPU minutes/seconds using procps units.
pub fn format_aux_row(row: &AuxRow<'_>, out: &mut impl fmt::Write) -> fmt::Result {
    fn tenths(value: u64, total: u64) -> u128 {
        (u128::from(value) * 1000)
            .checked_div(u128::from(total))
            .unwrap_or(0)
    }

    let cpu = tenths(row.cpu_ns, row.uptime_ns.saturating_sub(row.start_ns));
    let mem = tenths(row.resident_bytes, row.total_memory_bytes);
    let cpu_time = row.cpu_ns / 1_000_000_000;
    let cpu = alloc::format!("{}.{}", cpu / 10, cpu % 10);
    let mem = alloc::format!("{}.{}", mem / 10, mem % 10);
    let time = alloc::format!("{}:{:02}", cpu_time / 60, cpu_time % 60);
    // The target writer sends each `write_str` through the stdout scheme.
    // Render padding and fields together so a row needs only one write.
    let line = alloc::format!(
        "{:<8} {:>7} {:>4} {:>4} {:>6} {:>5} {:<8} {:<4} {:<5} {:>6} {}\n",
        row.user,
        row.pid,
        cpu,
        mem,
        row.virtual_bytes / 1024,
        row.resident_bytes / 1024,
        row.tty,
        row.state,
        row.start,
        time,
        row.command,
    );
    out.write_str(&line)
}

/// Convert the kernel diagnostic state words into a compact ps state letter.
#[must_use]
pub const fn process_state(state: u64, runnable: bool, in_syscall: u32) -> char {
    match state {
        0 => 'I',
        2 => 'Z',
        _ if runnable && in_syscall == 0 => 'R',
        _ => 'S',
    }
}

/// Label a sampled sleeping process using one blocked thread's syscall, if known.
#[must_use]
pub fn wait_label(state: char, syscall: Option<u64>) -> &'static str {
    use raven_abi::syscall::{PROC_WAIT6, Syscall};
    if state != 'S' {
        return "-";
    }
    let Some(syscall) = syscall else {
        return "unknown";
    };
    match syscall {
        n if n == Syscall::NANOSLEEP as u64 => "sleep",
        n if n == Syscall::FUTEX as u64 => "futex",
        n if n == Syscall::EVQ_WAIT as u64 => "event",
        n if n == Syscall::PROC_WAIT as u64 || n == PROC_WAIT6 as u64 => "child",
        n if n == Syscall::RECV as u64 => "receive",
        n if n == Syscall::CALL as u64 => "request",
        n if n == Syscall::READ as u64 => "read",
        n if n == Syscall::WRITE as u64 => "write",
        n if n == Syscall::IRQ_WAIT as u64 => "irq",
        _ => "unknown",
    }
}

/// The JSON record for one service-derived process entry.
///
/// The current `svc:` source exposes only the name, state and restart count. Process fields it
/// does not provide are `null` rather than fabricated values.
#[must_use]
pub fn process_record(status: &Status) -> Record {
    Record::new("process")
        .null("pid")
        .null("ppid")
        .null("uid")
        .null("gid")
        .string("state", &status.state)
        .string("name", &status.name)
        .null("command")
        .null("threads")
        .null("rss_bytes")
}

/// Format one status line as a single `kind:"process"` NDJSON object plus newline.
pub fn format_json_status(line: &str, out: &mut impl fmt::Write) -> Result<(), StatusError> {
    let status = parse_status(line)?;
    let mut writer = JsonWriter::new(out);
    writer
        .write_record(&process_record(&status))
        .map_err(|_| StatusError)
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
