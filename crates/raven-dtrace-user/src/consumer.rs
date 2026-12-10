// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Consumer state machine and record formatting.

use core::fmt::{self, Write};

use raven_abi::errno::Errno;
use raven_abi::types::Handle;

use crate::abi::{CpuStats, PATH_BYTES, PATH_FAULT, PATH_TRUNCATED, ProbeInfo, Record, Target};

/// Records read from the kernel and records selected by a filtered trace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TraceTally {
    /// Records read from the ring.
    pub read: usize,
    /// Records that matched the filter and were written.
    pub shown: usize,
}

/// Records read per kernel call by [`Consumer::trace`].
const RECORD_BATCH: usize = 32;
/// Pending entry records remembered for strace-style return printing.
const PENDING: usize = 64;

/// One entry record waiting for its return record.
#[derive(Clone, Copy)]
struct PendingCall {
    used: bool,
    pid: u32,
    tid: u32,
    syscall: u32,
    path: [u8; PATH_BYTES],
    path_len: u8,
    path_flags: u8,
    args: [u64; 4],
}

impl PendingCall {
    const EMPTY: Self = Self {
        used: false,
        pid: 0,
        tid: 0,
        syscall: 0,
        path: [0; PATH_BYTES],
        path_len: 0,
        path_flags: 0,
        args: [0; 4],
    };

    fn remember(record: &Record) -> Self {
        Self {
            used: true,
            pid: record.pid,
            tid: record.tid,
            syscall: record.syscall,
            path: record.path,
            path_len: record.path_len,
            path_flags: record.path_flags,
            args: [record.arg0, record.arg1, record.arg2, record.arg3],
        }
    }

    fn path(&self) -> &str {
        let end = usize::from(self.path_len).min(PATH_BYTES);
        core::str::from_utf8(self.path.get(..end).unwrap_or(&[])).unwrap_or("")
    }
}

/// A completed syscall call, ready for strace-style formatting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StraceCall<'a> {
    /// Process id of the calling thread.
    pub pid: u32,
    /// Parent process id of the calling thread.
    pub ppid: u32,
    /// Thread id of the calling thread.
    pub tid: u32,
    /// Lower-case syscall name.
    pub name: &'a str,
    /// Decoded first path argument; ignored when [`StraceCall::has_path`] is false.
    pub path: &'a str,
    /// `PATH_TRUNCATED`/`PATH_FAULT` of the decoded path.
    pub path_flags: u8,
    /// Raw argument registers (`arg0..arg3`).
    pub args: [u64; 4],
    /// True when the syscall carries a path argument.
    pub has_path: bool,
    /// True when the path came from the `execve` request (no extra register arguments).
    pub exec_request: bool,
    /// Raw return value.
    pub ret: i64,
    /// Native errno (zero on success).
    pub errno: u16,
}

/// The syscall backend the consumer drives.
///
/// The target implementation is [`crate::sys::SyscallKernel`]; the host tests use a fake, so the
/// consumer logic runs without a kernel.
pub trait TraceKernel {
    /// List probes; returns the total number and fills `out` up to its length.
    fn probe_list(&self, out: &mut [ProbeInfo]) -> Result<usize, Errno>;
    /// Enable one probe, optionally with a wakeup event handle.
    fn enable(&self, probe: u32, event: Handle) -> Result<(), Errno>;
    /// Disable one probe.
    fn disable(&self, probe: u32) -> Result<(), Errno>;
    /// Read at most `out.len()` records; returns the count.
    fn read(&self, out: &mut [Record]) -> Result<usize, Errno>;
    /// Read per-CPU statistics; returns the number of CPUs represented.
    fn stats(&self, out: &mut [CpuStats]) -> Result<usize, Errno>;
    /// Reset the rings; the caller disables every probe first.
    fn clear(&self) -> Result<(), Errno>;
    /// Install the kernel-side process/thread filter; `Target::NONE` clears it.
    fn target(&self, target: Target) -> Result<(), Errno>;
}

/// A DTrace consumer over one kernel backend.
pub struct Consumer<K: TraceKernel> {
    kernel: K,
}

impl<K: TraceKernel> Consumer<K> {
    /// Wrap a kernel backend.
    pub const fn new(kernel: K) -> Self {
        Self { kernel }
    }

    /// List the registered probes.
    pub fn list_probes(&self, out: &mut [ProbeInfo]) -> Result<usize, Errno> {
        self.kernel.probe_list(out)
    }

    /// Enable a probe without a wakeup event.
    pub fn enable(&self, probe: u32) -> Result<(), Errno> {
        self.kernel.enable(probe, Handle::NONE)
    }

    /// Enable a probe and signal `event` when a ring becomes non-empty.
    pub fn enable_with_event(&self, probe: u32, event: Handle) -> Result<(), Errno> {
        self.kernel.enable(probe, event)
    }

    /// Disable a probe.
    pub fn disable(&self, probe: u32) -> Result<(), Errno> {
        self.kernel.disable(probe)
    }

    /// Read one batch of records.
    pub fn read(&self, out: &mut [Record]) -> Result<usize, Errno> {
        self.kernel.read(out)
    }

    /// Read one batch of per-CPU statistics.
    pub fn stats(&self, out: &mut [CpuStats]) -> Result<usize, Errno> {
        self.kernel.stats(out)
    }

    /// Reset the rings.
    pub fn clear(&self) -> Result<(), Errno> {
        self.kernel.clear()
    }

    /// Install the kernel-side process/thread filter; [`Target::NONE`] clears it.
    pub fn set_target(&self, target: Target) -> Result<(), Errno> {
        self.kernel.target(target)
    }

    /// Read up to `batches` batches and visit every record.
    pub fn drain(
        &self,
        buffer: &mut [Record],
        batches: usize,
        mut visit: impl FnMut(&Record),
    ) -> Result<usize, Errno> {
        let mut total = 0usize;
        for _ in 0..batches {
            let count = self.read(buffer)?;
            if count == 0 {
                break;
            }
            for record in buffer.iter().take(count) {
                visit(record);
                total = total.saturating_add(1);
            }
        }
        Ok(total)
    }

    /// Read and format up to `count` records, selecting only records from `thread` when it is
    /// set. Returns the number of records read and the number written.
    ///
    /// The read is finite: each backend call asks for at most the number of matching records still
    /// needed (and at most the internal buffer size), so records beyond `count` stay in the kernel
    /// ring instead of being consumed silently. Non-matching records read while filtering are
    /// consumed by design.
    ///
    /// # Errors
    ///
    /// Returns the backend error, or [`Errno::EIO`] when a backend reports more records than the
    /// buffer holds or the writer fails.
    pub fn trace<W: Write>(
        &self,
        count: usize,
        thread: Option<u32>,
        writer: &mut W,
    ) -> Result<TraceTally, Errno> {
        let mut buffer = [Record::default(); RECORD_BATCH];
        let mut tally = TraceTally::default();
        while tally.shown < count {
            let want = (count - tally.shown).min(RECORD_BATCH);
            let read = self.read(&mut buffer[..want])?;
            if read == 0 {
                break;
            }
            let Some(records) = buffer.get(..read) else {
                return Err(Errno::EIO);
            };
            tally.read = tally.read.saturating_add(read);
            for record in records {
                if thread.is_some_and(|tid| record.tid != tid) {
                    continue;
                }
                format_record(record, writer).map_err(|_| Errno::EIO)?;
                writer.write_char('\n').map_err(|_| Errno::EIO)?;
                tally.shown = tally.shown.saturating_add(1);
                if tally.shown == count {
                    break;
                }
            }
        }
        Ok(tally)
    }

    /// Read and print completed syscalls in a strace-like form, selecting only records that
    /// match `target`. Returns the number of records read and of calls printed.
    ///
    /// Entry records are remembered per thread; the call is printed when its return record
    /// arrives, so the line carries the name, the decoded path/arguments, the raw return value
    /// and the errno. The kernel-side filter is expected to be set already; the consumer checks
    /// the target a second time so a stale filter can never print a foreign process.
    pub fn trace_strace<W: Write>(
        &self,
        count: usize,
        target: Target,
        writer: &mut W,
    ) -> Result<TraceTally, Errno> {
        let mut buffer = [Record::default(); RECORD_BATCH];
        let mut pending = [PendingCall::EMPTY; PENDING];
        let mut tally = TraceTally::default();
        while tally.shown < count {
            let want = RECORD_BATCH.min(count.saturating_sub(tally.shown).max(1));
            let read = self.read(&mut buffer[..want])?;
            if read == 0 {
                break;
            }
            let Some(records) = buffer.get(..read) else {
                return Err(Errno::EIO);
            };
            tally.read = tally.read.saturating_add(read);
            for record in records {
                if !target.matches_record(record.pid, record.tid, record.ppid) {
                    continue;
                }
                if record.probe == crate::abi::SYSCALL_ENTRY_ID as u16 {
                    pending[pending_slot(record.tid)] = PendingCall::remember(record);
                    continue;
                }
                if record.probe != crate::abi::SYSCALL_RETURN_ID as u16 {
                    continue;
                }
                let entry = take_pending(&mut pending, record.pid, record.tid, record.syscall);
                let call = strace_call(record, entry.as_ref());
                format_strace(&call, writer).map_err(|_| Errno::EIO)?;
                writer.write_char('\n').map_err(|_| Errno::EIO)?;
                tally.shown = tally.shown.saturating_add(1);
                if tally.shown == count {
                    break;
                }
            }
        }
        Ok(tally)
    }

    /// Read and print syscalls live at strace level.
    ///
    /// Every matching entry is printed immediately with `<unfinished>`, so a syscall that blocks
    /// remains visible. Its return completes a second line with the result and errno. `count`
    /// bounds the number of entry lines; the caller can still stop on a read of zero.
    pub fn trace_strace_live<W: Write>(
        &self,
        count: usize,
        target: Target,
        writer: &mut W,
    ) -> Result<TraceTally, Errno> {
        let mut buffer = [Record::default(); RECORD_BATCH];
        let mut pending = [PendingCall::EMPTY; PENDING];
        let mut tally = TraceTally::default();
        while tally.shown < count {
            let read = self.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            let Some(records) = buffer.get(..read) else {
                return Err(Errno::EIO);
            };
            tally.read = tally.read.saturating_add(read);
            for record in records {
                if !target.matches_record(record.pid, record.tid, record.ppid) {
                    continue;
                }
                if record.probe == crate::abi::SYSCALL_ENTRY_ID as u16 {
                    let call = strace_entry(record);
                    format_strace_entry(&call, writer).map_err(|_| Errno::EIO)?;
                    pending[pending_slot(record.tid)] = PendingCall::remember(record);
                    tally.shown = tally.shown.saturating_add(1);
                    if tally.shown >= count {
                        break;
                    }
                } else if record.probe == crate::abi::SYSCALL_RETURN_ID as u16 {
                    let entry = take_pending(&mut pending, record.pid, record.tid, record.syscall);
                    let call = strace_call(record, entry.as_ref());
                    format_strace(&call, writer).map_err(|_| Errno::EIO)?;
                    writer.write_char('\n').map_err(|_| Errno::EIO)?;
                }
            }
        }
        Ok(tally)
    }
}

/// The pending slot a thread starts its probe in.
fn pending_slot(tid: u32) -> usize {
    (tid as usize) % PENDING
}

/// Remove and return the pending entry for `pid`/`tid`/`syscall`.
fn take_pending(
    pending: &mut [PendingCall; PENDING],
    pid: u32,
    tid: u32,
    syscall: u32,
) -> Option<PendingCall> {
    let mask = PENDING - 1;
    let base = (tid as usize) & mask;
    for offset in 0..PENDING {
        let index = base.wrapping_add(offset) & mask;
        let slot = pending.get(index)?;
        if slot.used && slot.pid == pid && slot.tid == tid && slot.syscall == syscall {
            let entry = *slot;
            pending[index] = PendingCall::EMPTY;
            return Some(entry);
        }
    }
    None
}

/// Build the printable call from a return record and its remembered entry.
fn strace_call<'a>(record: &'a Record, entry: Option<&'a PendingCall>) -> StraceCall<'a> {
    let has_path = matches!(
        crate::abi::path_source(record.syscall),
        crate::abi::PathSource::Arg(_) | crate::abi::PathSource::ExecRequest
    );
    StraceCall {
        pid: record.pid,
        ppid: record.ppid,
        tid: record.tid,
        name: crate::abi::syscall_name(record.syscall),
        path: entry.map_or("", PendingCall::path),
        path_flags: entry.map_or(0, |entry| entry.path_flags),
        args: entry.map_or([0; 4], |entry| entry.args),
        has_path,
        exec_request: matches!(
            crate::abi::path_source(record.syscall),
            crate::abi::PathSource::ExecRequest
        ),
        ret: record.arg0 as i64,
        errno: record.arg1 as u16,
    }
}

/// Format the common prefix of a strace line: pid/tid, name and decoded path/arguments.
fn format_strace_prefix<W: fmt::Write>(call: &StraceCall<'_>, writer: &mut W) -> fmt::Result {
    write!(
        writer,
        "[pid={} ppid={} tid={}] {}",
        call.pid, call.ppid, call.tid, call.name
    )?;
    if call.has_path {
        if call.path_flags & PATH_FAULT != 0 {
            write!(writer, "(\"<fault>\"")?;
        } else if call.path_flags & PATH_TRUNCATED != 0 {
            write!(writer, "(\"{}...\"", call.path)?;
        } else {
            write!(writer, "(\"{}\"", call.path)?;
        }
        for argument in call
            .args
            .iter()
            .skip(1)
            .take(if call.exec_request { 0 } else { 2 })
        {
            write!(writer, ", {argument:#x}")?;
        }
    } else {
        write!(writer, "(")?;
        for (index, argument) in call.args.iter().enumerate() {
            if index != 0 {
                write!(writer, ", ")?;
            }
            write!(writer, "{argument:#x}")?;
        }
    }
    Ok(())
}

/// Build the printable call from an entry record, before its return exists.
fn strace_entry(record: &Record) -> StraceCall<'_> {
    let path_len = usize::from(record.path_len).min(PATH_BYTES);
    StraceCall {
        pid: record.pid,
        ppid: record.ppid,
        tid: record.tid,
        name: crate::abi::syscall_name(record.syscall),
        path: core::str::from_utf8(record.path.get(..path_len).unwrap_or(&[])).unwrap_or(""),
        path_flags: record.path_flags,
        args: [record.arg0, record.arg1, record.arg2, record.arg3],
        has_path: matches!(
            crate::abi::path_source(record.syscall),
            crate::abi::PathSource::Arg(_) | crate::abi::PathSource::ExecRequest
        ),
        exec_request: matches!(
            crate::abi::path_source(record.syscall),
            crate::abi::PathSource::ExecRequest
        ),
        ret: 0,
        errno: 0,
    }
}

/// Format one completed call the way strace/truss print it.
pub fn format_strace<W: fmt::Write>(call: &StraceCall<'_>, writer: &mut W) -> fmt::Result {
    format_strace_prefix(call, writer)?;
    write!(writer, ") = {}", call.ret)?;
    if call.errno != 0 {
        let errno = Errno(call.errno);
        write!(writer, " errno={} ({})", call.errno, errno.description())?;
    }
    Ok(())
}

/// Format one entry record immediately, before its return is known.
///
/// A blocked syscall has no return record; this line is what makes it visible at strace level.
pub fn format_strace_entry<W: fmt::Write>(call: &StraceCall<'_>, writer: &mut W) -> fmt::Result {
    format_strace_prefix(call, writer)?;
    write!(writer, ") <unfinished>\n")
}

/// Format one record as a single line.
///
/// A `syscall:::return` record carries the raw return value in `arg0` and the errno in `arg1`;
/// every other record keeps the entry layout (arguments in `arg0..arg3`).
pub fn format_record<W: fmt::Write>(record: &Record, writer: &mut W) -> fmt::Result {
    if record.probe == crate::abi::SYSCALL_RETURN_ID as u16 {
        return write!(
            writer,
            "cpu={} probe={} tid={} syscall={} ret={} errno={} ts={}",
            record.cpu,
            record.probe,
            record.tid,
            record.syscall,
            record.arg0 as i64,
            record.arg1,
            record.timestamp_ns
        );
    }
    write!(
        writer,
        "cpu={} probe={} tid={} syscall={} ts={} args={:#x},{:#x},{:#x},{:#x}",
        record.cpu,
        record.probe,
        record.tid,
        record.syscall,
        record.timestamp_ns,
        record.arg0,
        record.arg1,
        record.arg2,
        record.arg3
    )
}

#[cfg(test)]
#[path = "consumer_ut.rs"]
mod tests;
