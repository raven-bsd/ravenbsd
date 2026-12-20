// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Read-only procfs record model and Linux-compatible rendering.
//!
//! The server is a userspace S11 scheme server mounted at `/proc` by `vfsd`; this crate owns the
//! parts that must not drift: the path surface, the kernel process-info snapshot decode and the
//! Linux field order for `stat`/`status`. Process identity and resource counters are read
//! through the native read-only observation interfaces.
//!
//! Donor behaviour (read for outcome only, no expression copied): FreeBSD
//! `sys/fs/procfs/procfs.c` and NetBSD `sys/miscfs/procfs` render the process table from the
//! kernel's current process and `allproc`; Linux `fs/proc/array.c` `do_task_stat` defines the
//! field order procps parses.  The permissive BSD structure is ported; the userspace scheme
//! server itself is original Rust.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use raven_abi::observe::{CpuStats, IoStats, PROC_HZ, ProcessStats, SystemStats};
use raven_proto_fs::{DT_DIR, DT_REG, DirEntry, DirEntryHeader, ProtoError};

/// Identity words the kernel writes for `PROC_PID_INFO` with a 41-word buffer.
///
/// The native `ps -e` uses the same width (`userland/bin/ps/src/main.rs`): eight u64 identity
/// words followed by the command name at byte offset 64.
pub const PID_INFO_WORDS: usize = 41;

/// Width of the command-name window inside a [`PID_INFO_WORDS`] snapshot.
pub const COMMAND_BYTES: usize = (PID_INFO_WORDS - 8) * 8;

/// Linux `TASK_COMM_LEN`, including the terminator, caps `comm` in `/proc/<pid>/stat`.
pub const COMM_LEN: usize = 15;

/// Inode reserved for `/proc/meminfo`.
pub const MEMINFO_INO: u64 = SELF_INO - 1;
/// Inode for `/proc/net`.
pub const NET_INO: u64 = SELF_INO - 5;
/// Inode for `/proc/net/dev`.
pub const NET_DEV_INO: u64 = SELF_INO - 6;

/// System-wide procfs records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemFile {
    /// Physical memory.
    MemInfo,
    /// Aggregate and per-CPU times.
    Stat,
    /// Elapsed and CPU idle times.
    Uptime,
    /// Runnable-thread averages.
    LoadAvg,
    /// One `/proc/<pid>/stat` line per process, followed by a tab and either four
    /// space-separated byte counters (read, written, network RX, network TX) or
    /// an empty field when I/O accounting is unavailable.
    Processes,
    /// NUL-separated stat, meminfo, loadavg, uptime, net/dev and processes.
    /// Each open samples on first read. Missing optional sections are empty.
    SnapshotV1,
}

const SYSTEM_FILES: [(SystemFile, &str); 6] = [
    (SystemFile::MemInfo, "meminfo"),
    (SystemFile::Stat, "stat"),
    (SystemFile::Uptime, "uptime"),
    (SystemFile::LoadAvg, "loadavg"),
    (SystemFile::Processes, "processes"),
    (SystemFile::SnapshotV1, "snapshot-v1"),
];

impl SystemFile {
    /// Stable inode distinct from every PID and per-process file.
    #[must_use]
    pub const fn inode(self) -> u64 {
        match self {
            Self::Processes => NET_DEV_INO - 1,
            Self::SnapshotV1 => NET_DEV_INO - 2,
            _ => MEMINFO_INO - self as u64,
        }
    }
}

/// The record kind inside one `/proc/<pid>` directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `/proc/<pid>/stat`.
    Stat,
    /// `/proc/<pid>/status`.
    Status,
    /// `/proc/<pid>/io`.
    Io,
}

/// One parsed request path, relative to the `/proc` mount root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// The `/proc` directory itself.
    Root,
    /// One system-wide metrics file.
    System(SystemFile),
    /// `/proc/net`.
    Net,
    /// `/proc/net/dev`.
    NetDev,
    /// `/proc/self` as a directory.
    SelfDir,
    /// `/proc/self/stat` or `/proc/self/status`.
    SelfFile(Kind),
    /// `/proc/<pid>` as a directory.
    PidDir(u32),
    /// `/proc/<pid>/stat` or `/proc/<pid>/status`.
    PidFile(u32, Kind),
}

/// Parse one mount-relative path.
///
/// `path` is the S11 suffix after `proc:` and therefore normally starts with `/`.  Exactly the
/// contracted surface is accepted: the root, system files, `self`, `<pid>` and their
/// `stat`/`status` files.
#[must_use]
pub fn parse(path: &str) -> Option<Request> {
    let trimmed = path.trim_end_matches('/');
    let relative = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if relative.is_empty() {
        return Some(Request::Root);
    }
    let mut parts = relative.split('/');
    let first = parts.next()?;
    let second = parts.next();
    if parts.next().is_some() {
        return None;
    }
    if first == "net" {
        return match second {
            None => Some(Request::Net),
            Some("dev") => Some(Request::NetDev),
            _ => None,
        };
    }
    if second.is_none()
        && let Some((kind, _)) = SYSTEM_FILES.iter().find(|(_, name)| *name == first)
    {
        return Some(Request::System(*kind));
    }
    let (self_dir, pid) = if first == "self" {
        (true, None)
    } else {
        (false, Some(parse_pid(first)?))
    };
    match second {
        None => {
            if self_dir {
                Some(Request::SelfDir)
            } else {
                Some(Request::PidDir(pid?))
            }
        }
        Some("stat" | "status" | "io") => {
            let kind = match second {
                Some("stat") => Kind::Stat,
                Some("status") => Kind::Status,
                _ => Kind::Io,
            };
            if self_dir {
                Some(Request::SelfFile(kind))
            } else {
                Some(Request::PidFile(pid?, kind))
            }
        }
        Some(_) => None,
    }
}

fn parse_pid(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 10 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if text.len() > 1 && text.starts_with('0') {
        return None;
    }
    text.parse().ok().filter(|pid| *pid != 0)
}

/// One decoded `PROC_PID_INFO` snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PidInfo {
    /// Process id (word 0).
    pub pid: u32,
    /// Parent pid (word 1).
    pub ppid: u32,
    /// Process group id (word 2).
    pub pgid: u32,
    /// Session id (word 3).
    pub sid: u32,
    /// Real user id (word 4).
    pub uid: u32,
    /// Effective user id (word 5).
    pub euid: u32,
    /// Real group id (word 6).
    pub gid: u32,
    /// Effective group id (word 7).
    pub egid: u32,
    /// Command name bytes copied from the snapshot, without the terminator.
    command: [u8; COMMAND_BYTES],
    /// Number of valid bytes in [`Self::command`].
    command_len: usize,
}

impl PidInfo {
    /// Decode one 41-word snapshot.
    ///
    /// The kernel writes little-endian words; a short command window stops at the first NUL.
    #[must_use]
    pub fn decode(words: &[u64; PID_INFO_WORDS]) -> Self {
        let mut command = [0u8; COMMAND_BYTES];
        let mut command_len = 0;
        for word in words.iter().skip(8) {
            for byte in word.to_le_bytes() {
                if byte == 0 {
                    return Self {
                        pid: narrow(words[0]),
                        ppid: narrow(words[1]),
                        pgid: narrow(words[2]),
                        sid: narrow(words[3]),
                        uid: narrow(words[4]),
                        euid: narrow(words[5]),
                        gid: narrow(words[6]),
                        egid: narrow(words[7]),
                        command,
                        command_len,
                    };
                }
                if let Some(slot) = command.get_mut(command_len) {
                    *slot = byte;
                    command_len += 1;
                }
            }
        }
        Self {
            pid: narrow(words[0]),
            ppid: narrow(words[1]),
            pgid: narrow(words[2]),
            sid: narrow(words[3]),
            uid: narrow(words[4]),
            euid: narrow(words[5]),
            gid: narrow(words[6]),
            egid: narrow(words[7]),
            command,
            command_len,
        }
    }

    /// The command name as Linux `comm` records it.
    ///
    /// Linux `task->comm` and BSD `p_comm` hold the executable's last path component, while the
    /// kernel record carries `argv[0]`; the path prefix must not leak into the procps view.
    #[must_use]
    pub fn comm(&self) -> &[u8] {
        let name = self.command.get(..self.command_len).unwrap_or(&[]);
        let base = name.rsplit(|byte| *byte == b'/').next().unwrap_or(name);
        let length = base.len().min(COMM_LEN);
        base.get(..length).unwrap_or(&[])
    }

    /// Render the `/proc/<pid>/stat` line.
    ///
    /// Linux order starts `pid (comm) state ppid ...`.  The kernel exposes no process state and no
    /// time/memory counters, so the line ends after `comm`: a missing counter is absent, never a
    /// fabricated `0`.  procps `stat2proc` keeps the pid from the directory name and the command
    /// from the parenthesised field, which is the contract `ps -e -o pid,comm` needs.
    #[must_use]
    pub fn stat_text(&self) -> Vec<u8> {
        let mut text = String::new();
        push_u32(&mut text, self.pid);
        text.push_str(" (");
        push_comm(&mut text, self.comm());
        text.push(')');
        text.push('\n');
        text.into_bytes()
    }

    /// Render Linux-positioned fields through RSS. Device number and kernel flags have no
    /// compatible encoding here and are reported as zero, as for redacted stat fields.
    #[must_use]
    pub fn stat_with_usage(&self, stats: &ProcessStats) -> Vec<u8> {
        let mut text = String::new();
        self.append_stat(&mut text, stats);
        text.into_bytes()
    }

    /// Append one stat record directly into a batch, including its newline.
    pub fn append_stat(&self, text: &mut String, stats: &ProcessStats) {
        let _ = write!(text, "{} (", self.pid);
        push_comm(text, self.comm());
        let _ = writeln!(
            text,
            ") {} {} {} {} 0 {} 0 {} {} {} {} {} {} {} {} {} {} {} 0 {} {} {}",
            state_letter(stats),
            self.ppid,
            self.pgid,
            self.sid,
            stats.foreground_group,
            stats.minor_faults,
            stats.child_minor_faults,
            stats.major_faults,
            stats.child_major_faults,
            ticks(stats.user_ns),
            ticks(stats.system_ns),
            ticks(stats.child_user_ns),
            ticks(stats.child_system_ns),
            20 + stats.nice,
            stats.nice,
            stats.threads,
            ticks(stats.start_ns),
            stats.virtual_bytes,
            stats.resident_bytes / raven_abi::PAGE_SIZE as u64,
        );
    }

    /// Render the `/proc/<pid>/status` lines that the kernel can source truthfully.
    #[must_use]
    pub fn status_text(&self) -> Vec<u8> {
        let mut text = String::new();
        text.push_str("Name:\t");
        push_comm(&mut text, self.comm());
        text.push('\n');
        text.push_str("Tgid:\t");
        push_u32(&mut text, self.pid);
        text.push('\n');
        text.push_str("Pid:\t");
        push_u32(&mut text, self.pid);
        text.push('\n');
        text.push_str("PPid:\t");
        push_u32(&mut text, self.ppid);
        text.push('\n');
        text.push_str("Uid:\t");
        push_u32(&mut text, self.uid);
        text.push('\t');
        push_u32(&mut text, self.euid);
        text.push('\n');
        text.push_str("Gid:\t");
        push_u32(&mut text, self.gid);
        text.push('\t');
        push_u32(&mut text, self.egid);
        text.push('\n');
        text.into_bytes()
    }

    /// Append the measured process resource fields to the identity status.
    #[must_use]
    pub fn status_with_usage(&self, stats: &ProcessStats) -> Vec<u8> {
        let mut text = String::from_utf8(self.status_text()).unwrap_or_default();
        let _ = writeln!(
            text,
            "State:\t{}\nVmSize:\t{} kB\nVmRSS:\t{} kB\nThreads:\t{}\nvoluntary_ctxt_switches:\t{}\nnonvoluntary_ctxt_switches:\t{}",
            state_letter(stats),
            stats.virtual_bytes / 1024,
            stats.resident_bytes / 1024,
            stats.threads,
            stats.voluntary_switches,
            stats.involuntary_switches,
        );
        text.into_bytes()
    }
}

fn state_letter(stats: &ProcessStats) -> char {
    match stats.state as u8 {
        letter @ (b'I' | b'R' | b'S' | b'Z') => char::from(letter),
        _ => '?',
    }
}

fn ticks(ns: u64) -> u64 {
    ns / (1_000_000_000 / PROC_HZ)
}

/// Render physical memory counters in Linux's kB units.
#[must_use]
pub fn meminfo_text(stats: &SystemStats) -> Vec<u8> {
    alloc::format!(
        "MemTotal:       {:>8} kB\nMemFree:        {:>8} kB\n",
        stats.total_memory_bytes / 1024,
        stats.free_memory_bytes / 1024,
    )
    .into_bytes()
}

/// Render per-CPU and aggregate stat counters using Linux's positional format. Categories
/// Raven does not account separately are included in user/system/idle as appropriate.
#[must_use]
pub fn cpu_stat_text(cpus: &[CpuStats], stats: &SystemStats) -> Vec<u8> {
    let mut out = String::new();
    let totals = cpus.iter().fold(CpuStats::default(), |mut sum, cpu| {
        sum.user_ns = sum.user_ns.saturating_add(cpu.user_ns);
        sum.system_ns = sum.system_ns.saturating_add(cpu.system_ns);
        sum.idle_ns = sum.idle_ns.saturating_add(cpu.idle_ns);
        sum
    });
    write_cpu(&mut out, "cpu ", &totals);
    for cpu in cpus {
        let label = alloc::format!("cpu{}", cpu.index);
        write_cpu(&mut out, &label, cpu);
    }
    let _ = writeln!(
        out,
        "btime {}\nprocs_running {}",
        stats.boot_time_ns / 1_000_000_000,
        stats.runnable_threads
    );
    out.into_bytes()
}

fn write_cpu(out: &mut String, label: &str, stats: &CpuStats) {
    let _ = writeln!(
        out,
        "{label} {} 0 {} {} 0 0 0 0 0 0",
        ticks(stats.user_ns),
        ticks(stats.system_ns),
        ticks(stats.idle_ns)
    );
}

/// Render monotonic uptime and the sum of idle CPU time.
#[must_use]
pub fn uptime_text(cpus: &[CpuStats], stats: &SystemStats) -> Vec<u8> {
    let idle = cpus
        .iter()
        .fold(0u64, |sum, cpu| sum.saturating_add(cpu.idle_ns));
    let uptime = stats.uptime_ns / 10_000_000;
    let idle = idle / 10_000_000;
    alloc::format!(
        "{}.{:02} {}.{:02}\n",
        uptime / 100,
        uptime % 100,
        idle / 100,
        idle % 100
    )
    .into_bytes()
}

/// Render BSD runnable-thread load averages in the Linux procfs layout.
#[must_use]
pub fn loadavg_text(stats: &SystemStats) -> Vec<u8> {
    let [one, five, fifteen] = stats.load_hundredths;
    alloc::format!(
        "{}.{:02} {}.{:02} {}.{:02} {}/{} {}\n",
        one / 100,
        one % 100,
        five / 100,
        five % 100,
        fifteen / 100,
        fifteen % 100,
        stats.runnable_threads,
        stats.live_threads,
        stats.last_pid,
    )
    .into_bytes()
}

/// Render logical I/O and network application payload. Disk-block bytes are not inferred.
#[must_use]
pub fn io_text(stats: &IoStats) -> Vec<u8> {
    alloc::format!(
        "rchar: {}\nwchar: {}\nsyscr: {}\nsyscw: {}\nnet_rx_bytes: {}\nnet_tx_bytes: {}\n",
        stats.read_bytes,
        stats.write_bytes,
        stats.read_calls,
        stats.write_calls,
        stats.net_rx_bytes,
        stats.net_tx_bytes,
    )
    .into_bytes()
}

/// Interface frame counters provided by netd.
pub struct InterfaceStats {
    /// Interface name.
    pub name: String,
    /// Received frame bytes.
    pub rx_bytes: u64,
    /// Received frames.
    pub rx_packets: u64,
    /// Receive errors.
    pub rx_errors: u64,
    /// Receive drops.
    pub rx_drops: u64,
    /// Transmitted frame bytes.
    pub tx_bytes: u64,
    /// Transmitted frames.
    pub tx_packets: u64,
    /// Transmit errors.
    pub tx_errors: u64,
    /// Transmit drops.
    pub tx_drops: u64,
}

/// Render network interface frame counters using the Linux device-table positions.
#[must_use]
pub fn net_dev_text(interfaces: &[InterfaceStats]) -> Vec<u8> {
    let mut out = String::from(
        "Inter-|   Receive                                                |  Transmit\n\
         face |bytes packets errs drop fifo frame compressed multicast|bytes packets errs drop fifo colls carrier compressed\n",
    );
    for row in interfaces {
        let _ = writeln!(
            out,
            "{:>6}: {} {} {} {} 0 0 0 0 {} {} {} {} 0 0 0 0",
            row.name,
            row.rx_bytes,
            row.rx_packets,
            row.rx_errors,
            row.rx_drops,
            row.tx_bytes,
            row.tx_packets,
            row.tx_errors,
            row.tx_drops,
        );
    }
    out.into_bytes()
}

/// Packed directory listing for `/proc/net`.
#[must_use]
pub fn net_directory() -> Vec<u8> {
    let mut out = Vec::new();
    let _ = append_entry(&mut out, NET_DEV_INO, DT_REG, b"dev");
    out
}

fn narrow(word: u64) -> u32 {
    u32::try_from(word).unwrap_or(u32::MAX)
}

fn push_u32(text: &mut String, value: u32) {
    let mut digits = [0u8; 10];
    let mut index = digits.len();
    let mut rest = value;
    loop {
        index -= 1;
        if let Some(slot) = digits.get_mut(index) {
            *slot = b'0' + (rest % 10) as u8;
        }
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if let Some(bytes) = digits.get(index..)
        && let Ok(part) = core::str::from_utf8(bytes)
    {
        text.push_str(part);
    }
}

fn push_comm(text: &mut String, comm: &[u8]) {
    for byte in comm {
        // Linux keeps the raw comm; a non-UTF-8 byte becomes the printable escape `?` so the
        // record stays valid text instead of being silently dropped.
        let ch = if byte.is_ascii_graphic() || *byte == b' ' {
            char::from(*byte)
        } else {
            '?'
        };
        text.push(ch);
    }
}

/// Encode one packed directory entry, returning `false` when the name is too long.
#[must_use]
pub fn append_entry(out: &mut Vec<u8>, ino: u64, kind: u8, name: &[u8]) -> bool {
    let Ok(name_len) = u8::try_from(name.len()) else {
        return false;
    };
    if name_len == 0 {
        return false;
    }
    let entry = DirEntry {
        header: DirEntryHeader {
            ino,
            kind,
            name_len,
            pad: [0; 6],
        },
        name,
    };
    let length = entry.encoded_len();
    let start = out.len();
    out.resize(start + length, 0);
    match out.get_mut(start..start + length) {
        Some(slot) => entry.encode(slot).is_ok(),
        None => false,
    }
}

/// The `/proc` directory listing: fixed entries followed by the live PIDs.
#[must_use]
pub fn root_directory(pids: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = append_entry(&mut out, SELF_INO, DT_DIR, b"self");
    for (kind, name) in SYSTEM_FILES {
        let _ = append_entry(&mut out, kind.inode(), DT_REG, name.as_bytes());
    }
    let _ = append_entry(&mut out, NET_INO, DT_DIR, b"net");
    for pid in pids {
        let mut name = [0u8; 10];
        let text = write_pid(&mut name, *pid);
        let _ = append_entry(&mut out, u64::from(*pid), DT_DIR, text.as_bytes());
    }
    out
}

/// The `/proc/<pid>` and `/proc/self` directory listing.
#[must_use]
pub fn pid_directory(ino: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for (kind, name) in [
        (Kind::Stat, b"stat".as_slice()),
        (Kind::Status, b"status"),
        (Kind::Io, b"io"),
    ] {
        let _ = append_entry(&mut out, pid_file_inode(ino as u32, kind), DT_REG, name);
    }
    out
}

/// A process-file inode disjoint from PID-directory and global-file inodes.
#[must_use]
pub const fn pid_file_inode(pid: u32, kind: Kind) -> u64 {
    (1 << 32) + pid as u64 * 4 + kind as u64
}

/// Inode number reserved for the `self` entry.
pub const SELF_INO: u64 = u64::MAX;

/// Write a pid as canonical decimal into `name`, returning the used prefix.
fn write_pid(name: &mut [u8; 10], pid: u32) -> &str {
    let mut digits = [0u8; 10];
    let mut index = digits.len();
    let mut rest = pid;
    loop {
        index -= 1;
        if let Some(slot) = digits.get_mut(index) {
            *slot = b'0' + (rest % 10) as u8;
        }
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    let length = digits.len() - index;
    if let (Some(target), Some(source)) = (name.get_mut(..length), digits.get(index..)) {
        target.copy_from_slice(source);
        core::str::from_utf8(target).unwrap_or("0")
    } else {
        "0"
    }
}

/// Decode the 120-byte `PROC_CREATION_CONTEXT` record and return its client pid.
#[must_use]
pub fn creation_context_pid(record: &[u8]) -> Option<u32> {
    let bytes = record.get(16..24)?;
    let mut pid = [0u8; 8];
    pid.copy_from_slice(bytes);
    u32::try_from(u64::from_le_bytes(pid))
        .ok()
        .filter(|pid| *pid != 0)
}

/// Reject a malformed packed entry; kept for server-side readdir tests.
pub fn validate_entry(bytes: &[u8]) -> Result<(), ProtoError> {
    DirEntryHeader::decode(bytes).map(|_| ())
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
