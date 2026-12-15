// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The RavenBSD `dtrace` consumer utility.
//!
//! `-l` lists the registered probes, `-e/-d ID` enable or disable one, `-r N` prints up to `N`
//! records, `-s` prints per-CPU ring statistics, `-c` clears the rings, `-u` lists the USDT
//! marker sites and `-o FILE` appends every consumer line to `FILE` instead of standard output
//! (Illumos `dtrace -o`, `usr/src/cmd/dtrace/dtrace.c`). `--debug-console` explicitly selects
//! the kernel debug console for boot-time debugging. The host build is a stub so
//! `cargo test`/clippy can check the manifest.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
use alloc::vec::Vec;

/// Where the consumer writes its records and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output<'a> {
    /// Standard output (fd 1).
    Stdout,
    /// The kernel debug console, selected explicitly with `--debug-console`.
    Console,
    /// A file opened for append.
    File(&'a str),
}

/// Why an output option was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputError {
    /// `-o` was given without a path.
    MissingPath,
    /// The path was empty.
    EmptyPath,
}

/// Split the consumer arguments into an optional output path and the parsed options.
///
/// `-o FILE` and `-oFILE` are both accepted, matching the donor's `getopt` handling. A missing
/// path is an error so the caller prints the usage line instead of silently writing nowhere.
pub fn split_output<'a>(args: &[&'a str]) -> Result<(Output<'a>, Vec<&'a str>), OutputError> {
    let mut output = Output::Stdout;
    let mut rest = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let argument = args[index];
        if argument == "--debug-console" {
            output = Output::Console;
            index += 1;
            continue;
        }
        if argument == "-o" {
            let Some(path) = args.get(index + 1) else {
                return Err(OutputError::MissingPath);
            };
            if path.is_empty() {
                return Err(OutputError::EmptyPath);
            }
            output = Output::File(path);
            index += 2;
            continue;
        }
        if let Some(path) = argument.strip_prefix("-o")
            && !path.is_empty()
        {
            output = Output::File(path);
            index += 1;
            continue;
        }
        rest.push(argument);
        index += 1;
    }
    Ok((output, rest))
}

#[cfg(target_os = "none")]
mod program {
    use core::fmt::{self, Write};

    use raven_dtrace_user::abi::{SYSCALL_ENTRY_ID, SYSCALL_RETURN_ID, name, provider};
    use raven_dtrace_user::sys::SyscallKernel;
    use raven_dtrace_user::{Consumer, CpuStats, ProbeInfo, Target, TraceTally, parse_args};
    use raven_proto_fs::{O_CREAT, O_RDWR};
    use raven_rt::entry;

    use crate::{Output, split_output};

    entry!(main);

    /// One consumer output sink: standard output, the debug console or an append-mode file.
    enum Sink {
        Stdout,
        Console,
        File(raven_rt::fs::File),
    }

    impl Write for Sink {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            match self {
                Self::Stdout => raven_rt::write_stdout(text.as_bytes()).map_err(|_| fmt::Error),
                Self::Console => {
                    raven_rt::stdio::console_write(text.as_bytes()).map_err(|_| fmt::Error)
                }
                Self::File(file) => write_all(file, text.as_bytes()),
            }
        }
    }

    /// Write every byte, retrying partial writes.
    fn write_all(file: &mut raven_rt::fs::File, bytes: &[u8]) -> fmt::Result {
        let mut offset = 0usize;
        while offset < bytes.len() {
            match file.write(&bytes[offset..]) {
                Ok(0) | Err(_) => return Err(fmt::Error),
                Ok(written) => offset = offset.saturating_add(written),
            }
        }
        Ok(())
    }

    /// Compose one consumer line into `sink`; a closed file ends the command quietly.
    fn say(sink: &mut Sink, args: fmt::Arguments<'_>) -> i32 {
        match sink.write_fmt(args) {
            Ok(()) => 0,
            Err(_) => 1,
        }
    }

    fn usage() {
        raven_rt::println!(
            "usage: dtrace [-l] [-e id] [-d id] [-p pid] [-t tid] [-f] [-r count] [-s] [-c] [-u] [-o file] [--debug-console] [-h]"
        );
    }

    fn main(args: raven_rt::Args) -> i32 {
        let raw: alloc::vec::Vec<&'static str> = args.iter().skip(1).collect();
        if raw
            .first()
            .is_some_and(|arg| matches!(*arg, "capture" | "report"))
        {
            use raven_dtrace_user::{
                capture_args::{self, Command},
                capture_live::{self, Outcome},
            };
            return match capture_args::parse(&raw) {
                Ok(Command::Capture(target, seconds)) => {
                    let mut kernel = raven_dtrace_user::capture_sys::CaptureKernel;
                    match capture_live::capture(&mut kernel, &mut Sink::Stdout, target, seconds) {
                        Ok(Outcome::Clean) => 0,
                        Ok(Outcome::Lossy) => 3,
                        Err(error) => {
                            raven_rt::eprintln!("dtrace: capture: {error:?}");
                            1
                        }
                    }
                }
                Ok(Command::Help) => {
                    raven_rt::println!(
                        "usage: dtrace capture (--pid PID [--follow] | --service SCHEME) [--seconds 1..60] [--serial]\nSCHEME: file ufs block disk initfs; default 10 seconds; serial only"
                    );
                    0
                }
                _ => 2,
            };
        }
        let (output, filtered) = match split_output(&raw) {
            Ok(parts) => parts,
            Err(_) => {
                usage();
                return 2;
            }
        };
        let options = match parse_args(filtered.iter().copied()) {
            Ok(options) => options,
            Err(_) => {
                usage();
                return 2;
            }
        };
        if options.help {
            usage();
            return 0;
        }
        let mut sink = match output {
            Output::Stdout => Sink::Stdout,
            Output::Console => Sink::Console,
            Output::File(path) => {
                // `-o` creates a missing file and writes one that already exists. The
                // file-scheme create path is the one the release tooling uses (`touch`
                // creates the file first), so request CREATE only when it is missing.
                let flags = if raven_rt::fs::stat(path).is_ok() {
                    O_RDWR
                } else {
                    O_RDWR | O_CREAT
                };
                match raven_rt::fs::open(path, flags) {
                    Ok(file) => Sink::File(file),
                    Err(error) => {
                        raven_rt::eprintln!("dtrace: {path}: {}", error.description());
                        return 1;
                    }
                }
            }
        };
        let consumer = Consumer::new(SyscallKernel);
        let mut status = 0;
        let pid = options.pid.unwrap_or(0);
        let tid = options.thread.unwrap_or(0);
        let target = if options.follow {
            Target::following(pid, tid)
        } else {
            Target::new(pid, tid)
        };
        // `-p 0` is the wildcard: all processes, strace output. A filter requested without a
        // value still clears a filter a previous invocation left behind.
        let strace = options.pid.is_some() || options.thread.is_some() || options.follow;
        if strace && let Err(error) = consumer.set_target(target) {
            let _ = say(
                &mut sink,
                format_args!(
                    "dtrace: cannot trace pid={} tid={}: {}\n",
                    target.pid,
                    target.tid,
                    error.description()
                ),
            );
            return 1;
        }
        if options.list || options.is_empty() {
            status |= list(&consumer, &mut sink);
        }
        if let Some(probe) = options.enable {
            if consumer.enable(probe).is_ok() {
                status |= say(&mut sink, format_args!("dtrace: probe {probe} enabled\n"));
            } else {
                let _ = say(
                    &mut sink,
                    format_args!("dtrace: cannot enable probe {probe}\n"),
                );
                status = 1;
            }
        }
        if let Some(count) = options.read {
            status |= read(&consumer, count, target, strace, &mut sink);
            // Detach: the filter never outlives the trace session that installed it, so a
            // recycled pid cannot inherit it.
            if strace && consumer.set_target(Target::NONE).is_err() {
                status = 1;
            }
        }
        if options.stats {
            status |= stats(&consumer, &mut sink);
        }
        if let Some(probe) = options.disable {
            if consumer.disable(probe).is_ok() {
                status |= say(&mut sink, format_args!("dtrace: probe {probe} disabled\n"));
            } else {
                let _ = say(
                    &mut sink,
                    format_args!("dtrace: cannot disable probe {probe}\n"),
                );
                status = 1;
            }
        }
        if options.clear {
            if consumer.clear().is_ok() {
                status |= say(&mut sink, format_args!("dtrace: rings cleared\n"));
            } else {
                let _ = say(&mut sink, format_args!("dtrace: cannot clear the rings\n"));
                status = 1;
            }
        }
        if options.usdt {
            status |= usdt(&mut sink);
        }
        if let Sink::File(file) = sink {
            let _ = file.close();
        }
        status
    }

    fn list(consumer: &Consumer<SyscallKernel>, sink: &mut Sink) -> i32 {
        let mut probes = [ProbeInfo::default(); 8];
        match consumer.list_probes(&mut probes) {
            Ok(count) => {
                let mut status = 0;
                for info in probes.iter().take(count.min(probes.len())) {
                    status |= say(
                        sink,
                        format_args!("{} {} {}\n", info.id, provider(info), name(info)),
                    );
                }
                status
            }
            Err(error) => {
                say(sink, format_args!("dtrace: {}\n", error.description()));
                1
            }
        }
    }

    fn read(
        consumer: &Consumer<SyscallKernel>,
        count: usize,
        target: Target,
        strace: bool,
        sink: &mut Sink,
    ) -> i32 {
        let tally = if strace {
            // A strace session needs both directions. Enabling here means `-p`/`-t`/`-f` do not
            // require the operator to chain `-e 1; -e 2`; an explicitly enabled probe stays
            // enabled (the kernel mask is idempotent).
            let _ = consumer.enable(SYSCALL_ENTRY_ID);
            let _ = consumer.enable(SYSCALL_RETURN_ID);
            let mut total = TraceTally::default();
            while total.shown < count {
                let part = match consumer.trace_strace_live(count - total.shown, target, sink) {
                    Ok(part) => part,
                    Err(error) => {
                        say(sink, format_args!("dtrace: {}\n", error.description()));
                        return 1;
                    }
                };
                total.read = total.read.saturating_add(part.read);
                total.shown = total.shown.saturating_add(part.shown);
                if part.shown == 0 {
                    // A quiet system has no record yet: wait for the next syscall instead of
                    // ending the trace before the service we are debugging starts.
                    let _ = raven_rt::nanosleep(1_000_000);
                }
            }
            Ok(total)
        } else {
            consumer.trace(count, None, sink)
        };
        let tally = match tally {
            Ok(tally) => tally,
            Err(error) => {
                say(sink, format_args!("dtrace: {}\n", error.description()));
                return 1;
            }
        };
        let dropped = match total_drops(consumer) {
            Ok(dropped) => dropped,
            Err(error) => {
                say(sink, format_args!("dtrace: {}\n", error.description()));
                return 1;
            }
        };
        if strace {
            return say(
                sink,
                format_args!(
                    "dtrace: target pid={} tid={} read={} shown={} dropped={dropped}\n",
                    target.pid, target.tid, tally.read, tally.shown
                ),
            );
        }
        say(
            sink,
            format_args!(
                "dtrace: thread=all read={} shown={} dropped={dropped}\n",
                tally.read, tally.shown
            ),
        )
    }
    fn total_drops(consumer: &Consumer<SyscallKernel>) -> Result<u64, raven_dtrace_user::Errno> {
        let mut entries = [CpuStats::default(); 8];
        let cpus = consumer.stats(&mut entries)?;
        let mut dropped = 0u64;
        for entry in entries.iter().take(cpus.min(entries.len())) {
            dropped = dropped.saturating_add(entry.dropped);
        }
        Ok(dropped)
    }

    fn stats(consumer: &Consumer<SyscallKernel>, sink: &mut Sink) -> i32 {
        let mut entries = [CpuStats::default(); 8];
        match consumer.stats(&mut entries) {
            Ok(cpus) => {
                let mut status = 0;
                for (index, entry) in entries.iter().take(cpus.min(entries.len())).enumerate() {
                    status |= say(
                        sink,
                        format_args!(
                            "cpu {index}: produced={} consumed={} dropped={} capacity={}\n",
                            entry.produced, entry.consumed, entry.dropped, entry.capacity
                        ),
                    );
                }
                status
            }
            Err(error) => {
                say(sink, format_args!("dtrace: {}\n", error.description()));
                1
            }
        }
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn usdt(sink: &mut Sink) -> i32 {
        let mut status = 0;
        for probe in raven_dtrace_user::USDT_PROBES {
            status |= say(
                sink,
                format_args!(
                    "{} {} args={:?} site=0x{:x} opcode=0x{:x}\n",
                    probe.provider,
                    probe.name,
                    probe.args,
                    probe.site_address(),
                    raven_dtrace_user::site_opcode()
                ),
            );
        }
        status
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    fn usdt(_sink: &mut Sink) -> i32 {
        0
    }
}

#[cfg(not(target_os = "none"))]
mod host;

#[cfg(not(target_os = "none"))]
fn main() {
    std::process::exit(host::main());
}

#[cfg(test)]
#[path = "main_ut.rs"]
mod tests;
