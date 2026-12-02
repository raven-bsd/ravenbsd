// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Consumer state machine and record formatting.

use core::fmt::{self, Write};

use raven_abi::errno::Errno;
use raven_abi::types::Handle;

use crate::abi::{CpuStats, ProbeInfo, Record};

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
