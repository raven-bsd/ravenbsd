// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The RavenBSD `ps` utility: list `svc:` services as `NAME STATE RESTARTS`.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
// The runtime has no safe process-info wrappers yet; the two raw read-only calls below have
// SAFETY comments and caller-owned fixed-size buffers.
#![allow(unsafe_code)]

extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use core::fmt;

    use raven_abi::errno::Errno;
    use raven_output::{ErrorEnvelope, JsonWriter};
    use raven_proto_fs::O_RDONLY;
    use raven_ps::{
        Action, AuxRow, ExtendedRow, ProcessRow, format_aux_header, format_aux_row,
        format_extended_header, format_extended_row, format_json_status, format_posix_header,
        format_posix_row, format_status, parse_args, process_state, wait_label,
    };
    use raven_rt::entry;

    entry!(main);

    const TOOL: &str = "ps";
    const PROC_PID_INFO: usize = 0x3A;
    const INFO_WORDS: usize = 61;

    struct Console;

    impl fmt::Write for Console {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            raven_rt::print!("{text}");
            Ok(())
        }
    }

    struct StderrConsole;

    impl fmt::Write for StderrConsole {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            raven_rt::eprint!("{text}");
            Ok(())
        }
    }

    fn read_status(name: &str) -> Result<alloc::string::String, raven_abi::errno::Errno> {
        let path = format!("svc:/{name}");
        let mut file = raven_rt::fs::open(&path, O_RDONLY)?;
        let data = file.read_to_vec()?;
        let _ = file.close();
        core::str::from_utf8(&data)
            .map(alloc::string::String::from)
            .map_err(|_| raven_abi::errno::Errno::EPROTO)
    }

    fn status(name: &str) -> Result<alloc::string::String, raven_abi::errno::Errno> {
        let text = read_status(name)?;
        let mut formatted = alloc::string::String::new();
        format_status(&text, &mut formatted).map_err(|_| raven_abi::errno::Errno::EPROTO)?;
        Ok(formatted)
    }

    fn pid_info(pid: i32) -> Result<[u64; INFO_WORDS], Errno> {
        let mut words = [0u64; INFO_WORDS];
        // SAFETY: PROC_PID_INFO takes a scalar pid and a live 41-word array owned by the
        // caller; the kernel validates the pid and writes the identity plus the command name.
        let raw = unsafe {
            raven_rt::sys::syscall3(
                PROC_PID_INFO,
                pid as isize as usize,
                words.as_mut_ptr() as usize,
                words.len(),
            )
        };
        Errno::from_ret(raw)?;
        Ok(words)
    }

    fn command_name(words: &[u64; INFO_WORDS]) -> String {
        let mut bytes = Vec::new();
        for word in &words[8..41] {
            for byte in word.to_le_bytes() {
                if byte == 0 {
                    return if bytes.is_empty() {
                        "?".to_string()
                    } else {
                        String::from_utf8_lossy(&bytes).into_owned()
                    };
                }
                bytes.push(byte);
            }
        }
        if bytes.is_empty() {
            "?".to_string()
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        }
    }

    fn posix_table(diag: bool) -> i32 {
        let rows = match identity_rows() {
            Ok(rows) => rows,
            Err(error) => return observation_error(error),
        };
        if diag {
            raven_rt::println!(
                "PID PPID PGID SID STATE RUN SYS PC WAIT INSYS SUB RECV SEND WN WKEY CMD"
            );
            for words in &rows {
                raven_rt::println!(
                    "{} {} {} {} {} {} {:#x} {:#x} {:#x} {} {} {} {} {} {:#x} {}",
                    words[0],
                    words[1],
                    words[2],
                    words[3],
                    words[41],
                    words[42],
                    words[43],
                    words[44],
                    words[45],
                    words[46],
                    words[47],
                    words[48],
                    words[49],
                    words[53],
                    words[54],
                    command_name(words)
                );
            }
            return 0;
        }
        let mut console = Console;
        if format_posix_header(&mut console).is_err() {
            return 1;
        }
        for words in &rows {
            let row = ProcessRow {
                pid: i32::try_from(words[0]).unwrap_or(1),
                ppid: i32::try_from(words[1]).unwrap_or(0),
                uid: u32::try_from(words[4]).unwrap_or(0),
                gid: u32::try_from(words[6]).unwrap_or(0),
                cmd: command_name(words),
            };
            if format_posix_row(&row, &mut console).is_err() {
                return 1;
            }
        }
        0
    }

    fn passwd_names() -> String {
        raven_rt::fs::read_to_vec("file:/etc/passwd")
            .ok()
            .and_then(|bytes| core::str::from_utf8(&bytes).ok().map(String::from))
            .unwrap_or_default()
    }

    fn user_for(uid: u32, passwd: &str) -> String {
        for line in passwd.lines() {
            let mut fields = line.split(':');
            let Some(name) = fields.next() else { continue };
            if fields.next().is_none() {
                continue;
            }
            let Some(id) = fields.next() else { continue };
            if id.parse::<u32>().ok() == Some(uid) && !name.is_empty() {
                return String::from(name);
            }
        }
        format!("{uid}")
    }

    fn process_table() -> i32 {
        let rows = match identity_rows() {
            Ok(rows) => rows,
            Err(error) => return observation_error(error),
        };
        let passwd = passwd_names();
        let mut console = Console;
        if format_extended_header(&mut console).is_err() {
            return 1;
        }
        for words in &rows {
            let uid = u32::try_from(words[4]).unwrap_or(0);
            let row = ExtendedRow {
                user: user_for(uid, &passwd),
                pid: i32::try_from(words[0]).unwrap_or(1),
                ppid: i32::try_from(words[1]).unwrap_or(0),
                pgid: i32::try_from(words[2]).unwrap_or(0),
                sid: i32::try_from(words[3]).unwrap_or(0),
                state: process_state(
                    words[41],
                    words[42] != 0,
                    u32::try_from(words[46]).unwrap_or(0),
                ),
                cmd: command_name(words),
            };
            if format_extended_row(&row, &mut console).is_err() {
                return 1;
            }
        }
        0
    }

    fn identity_rows() -> Result<Vec<[u64; INFO_WORDS]>, Errno> {
        let mut rows = Vec::new();
        for pid in raven_rt::observe::pids()? {
            let Ok(pid) = i32::try_from(pid) else {
                continue;
            };
            match pid_info(pid) {
                Ok(words) => rows.push(words),
                Err(Errno::ESRCH) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(rows)
    }

    fn observation_error(error: Errno) -> i32 {
        raven_rt::eprintln!("{TOOL}: process observation: {}", error.description());
        1
    }

    fn wait_table() -> Result<(), Errno> {
        let rows = identity_rows()?;
        raven_rt::println!("PID PPID STAT WAIT THREADS COMMAND");
        for words in &rows {
            let stats = match raven_rt::observe::process(words[0] as u32) {
                Ok(stats) => stats,
                Err(Errno::ESRCH) => continue,
                Err(error) => return Err(error),
            };
            let state = char::from(stats.state as u8);
            let syscall = if state == 'S' {
                raven_rt::observe::wait_syscall(words[0] as u32)
                    .ok()
                    .flatten()
            } else {
                None
            };
            let wait = wait_label(state, syscall);
            let command: String = command_name(words)
                .chars()
                .map(|ch| if ch.is_control() { '?' } else { ch })
                .collect();
            raven_rt::println!(
                "{} {} {state} {wait} {} {command}",
                words[0],
                words[1],
                stats.threads
            );
        }
        Ok(())
    }

    fn aux_table() -> Result<(), Errno> {
        let mut samples = Vec::new();
        for words in identity_rows()? {
            match raven_rt::observe::process(words[0] as u32) {
                Ok(stats) => samples.push((words, stats)),
                Err(Errno::ESRCH) => {}
                Err(error) => return Err(error),
            }
        }
        let system = raven_rt::observe::system()?;
        let passwd = passwd_names();
        let mut out = Console;
        format_aux_header(&mut out).map_err(|_| Errno::EIO)?;
        for (words, stats) in samples {
            let mut state = String::new();
            state.push(match stats.state as u8 {
                value @ (b'I' | b'R' | b'S' | b'Z') => char::from(value),
                _ => '?',
            });
            if stats.nice < 0 {
                state.push('<');
            } else if stats.nice > 0 {
                state.push('N');
            }
            if words[0] == words[3] {
                state.push('s');
            }
            if stats.threads > 1 {
                state.push('l');
            }
            if stats.foreground_group > 0 && stats.foreground_group as u64 == words[2] {
                state.push('+');
            }
            let user = user_for(words[5] as u32, &passwd);
            let mut command = command_name(&words);
            command = command
                .chars()
                .map(|ch| if ch.is_control() { '?' } else { ch })
                .collect();
            let start = start_label(system, stats.start_ns);
            format_aux_row(
                &AuxRow {
                    user: &user,
                    pid: words[0] as u32,
                    uptime_ns: system.uptime_ns,
                    start_ns: stats.start_ns,
                    cpu_ns: stats.user_ns.saturating_add(stats.system_ns),
                    resident_bytes: stats.resident_bytes,
                    virtual_bytes: stats.virtual_bytes,
                    total_memory_bytes: system.total_memory_bytes,
                    tty: "?",
                    state: &state,
                    start: &start,
                    command: &command,
                },
                &mut out,
            )
            .map_err(|_| Errno::EIO)?;
        }
        Ok(())
    }

    fn start_label(system: raven_abi::observe::SystemStats, start_ns: u64) -> String {
        if system.boot_time_ns == 0 {
            return String::from("?");
        }
        let start = system.boot_time_ns.saturating_add(start_ns) / 1_000_000_000;
        let now = system.boot_time_ns.saturating_add(system.uptime_ns) / 1_000_000_000;
        let Ok(start) = raven_libc_time::tz::convert::gmtime_r(start as i64) else {
            return String::from("?");
        };
        let Ok(now) = raven_libc_time::tz::convert::gmtime_r(now as i64) else {
            return String::from("?");
        };
        if start.tm_year != now.tm_year {
            format!("{:04}", start.tm_year + 1900)
        } else if start.tm_yday != now.tm_yday {
            const MONTH: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            let month = MONTH.get(start.tm_mon as usize).unwrap_or(&"???");
            format!("{month}{:02}", start.tm_mday)
        } else {
            format!("{:02}:{:02}", start.tm_hour, start.tm_min)
        }
    }

    fn json_error(code: &str, message: &str, name: Option<&str>) {
        let mut envelope = ErrorEnvelope::new(code, message);
        if let Some(name) = name {
            envelope = envelope.with_context("name", name);
        }
        let mut writer = JsonWriter::new(StderrConsole);
        let _ = writer.write_error(&envelope);
    }

    fn list(json: bool) -> i32 {
        let entries = match raven_rt::fs::read_dir("svc:") {
            Ok(entries) => entries,
            Err(error) => {
                if json {
                    json_error("EIO", error.description(), None);
                } else {
                    raven_rt::eprintln!("{TOOL}: svc: {}", error.description());
                }
                return 1;
            }
        };
        let mut console = Console;
        let mut failed = false;
        for entry in entries {
            let text = match read_status(&entry.name) {
                Ok(text) => text,
                Err(error) => {
                    if json {
                        json_error("EIO", error.description(), Some(&entry.name));
                    } else {
                        raven_rt::eprintln!("{TOOL}: {}: {}", entry.name, error.description());
                    }
                    failed = true;
                    continue;
                }
            };
            let result = if json {
                format_json_status(&text, &mut console)
            } else {
                format_status(&text, &mut console)
            };
            if result.is_err() {
                if json {
                    json_error("EPROTO", "bad service status line", Some(&entry.name));
                } else {
                    raven_rt::eprintln!("{TOOL}: {}: bad service status", entry.name);
                }
                failed = true;
            }
        }
        i32::from(failed)
    }

    fn selftest() -> i32 {
        let entries = match raven_rt::fs::read_dir("svc:") {
            Ok(entries) => entries,
            Err(error) => {
                raven_rt::eprintln!("{TOOL}: svc: {}", error.description());
                return 1;
            }
        };
        if entries.is_empty() {
            raven_rt::eprintln!("{TOOL}: no services");
            return 1;
        }
        for entry in entries {
            if status(&entry.name).is_err() {
                raven_rt::eprintln!("{TOOL}: {}: bad status", entry.name);
                return 1;
            }
        }
        raven_rt::println!("{TOOL}: selftest ok");
        0
    }

    fn main(args: raven_rt::Args) -> i32 {
        match parse_args(args.iter().skip(1)) {
            Ok(Action::Process) => process_table(),
            Ok(Action::Aux) => aux_table().map_or_else(observation_error, |()| 0),
            Ok(Action::List) => list(false),
            Ok(Action::ListJson) => list(true),
            Ok(Action::Posix) => posix_table(false),
            Ok(Action::PosixDiag) => posix_table(true),
            Ok(Action::Wait) => wait_table().map_or_else(observation_error, |()| 0),
            Ok(Action::Selftest) => selftest(),
            Err(error) => {
                raven_rt::eprintln!("{error}");
                2
            }
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
