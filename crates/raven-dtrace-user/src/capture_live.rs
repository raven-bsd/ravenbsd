// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded capture/export loop with an injectable native syscall backend.

use crate::capture_args::Selection;
use core::fmt::Write;
use raven_dtrace_core::{
    capture::{CaptureInfo, CaptureRecord},
    capture_serial::{Begin, End, Frame, Mode, Reason, encode_console as encode},
};

/// Maximum event lines emitted in one serial polling interval.
pub const BATCH: usize = 4;
/// Delay between polling intervals.
pub const CADENCE_NS: u64 = 100_000_000;
/// Maximum native batch accepted by the capture read syscall.
pub const BUFFERED_BATCH: usize = 64;
const BUFFERED_CADENCE_NS: u64 = 25_000_000;

/// Native operations. Implementations must not manufacture records or infer EOF from an empty read.
pub trait Backend {
    /// Native backend failure, retained on an error path.
    type Error;
    /// Root-only begin; validates target and legacy bank exclusion atomically.
    fn begin(&mut self, selection: Selection, duration_ms: u64) -> Result<u64, Self::Error>;
    /// Versioned snapshot; sealed counters are final.
    fn info(&mut self, generation: u64) -> Result<CaptureInfo, Self::Error>;
    /// Pop up to `out.len()` records, without formatting or I/O in the kernel.
    fn read(&mut self, generation: u64, out: &mut [CaptureRecord]) -> Result<usize, Self::Error>;
    /// Stop publishers and quiesce the bank.
    fn seal(&mut self, generation: u64) -> Result<(), Self::Error>;
    /// Release ownership; called exactly once after a successful begin.
    fn end(&mut self, generation: u64) -> Result<(), Self::Error>;
    /// Monotonic time, not time spent exporting.
    fn now_ns(&mut self) -> Result<u64, Self::Error>;
    /// Sleep a bounded interval without catch-up bursts.
    fn sleep_ns(&mut self, ns: u64) -> Result<(), Self::Error>;
}

/// Why an exporter could not finish normally.
#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// A native operation failed.
    Backend(E),
    /// Console or sink write failed.
    Output,
    /// Invalid or contradictory data from the producer.
    Protocol,
}

/// Clean or explicitly lossy completed export; not the traced operation's exit code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every attempted event was exported and no coverage was lost.
    Clean,
    /// Loss counters, incomplete handoff or a bounded final drain prevented a complete history.
    Lossy,
}

/// Capture, seal, drain and release, with no guest filesystem dependency.
pub fn capture<B: Backend>(
    backend: &mut B,
    sink: &mut impl Write,
    selection: Selection,
    seconds: u8,
) -> Result<Outcome, Error<B::Error>> {
    capture_with::<B, BATCH>(
        backend,
        sink,
        selection,
        seconds,
        CADENCE_NS,
        u64::MAX,
        || false,
    )
}

/// Capture to an in-memory sink with larger batches, a record cap and an explicit stop request.
///
/// The sink must not block on serial or storage. The exported transcript uses the same format as
/// [`capture`]; cancellation seals the bank so counts and losses remain available.
pub fn capture_buffered<B: Backend>(
    backend: &mut B,
    sink: &mut impl Write,
    selection: Selection,
    seconds: u8,
    stop: impl Fn() -> bool,
) -> Result<Outcome, Error<B::Error>> {
    capture_with::<B, BUFFERED_BATCH>(
        backend,
        sink,
        selection,
        seconds,
        BUFFERED_CADENCE_NS,
        crate::capture_report::REPORT_RECORDS as u64,
        stop,
    )
}

fn capture_with<B: Backend, const N: usize>(
    backend: &mut B,
    sink: &mut impl Write,
    selection: Selection,
    seconds: u8,
    cadence_ns: u64,
    limit: u64,
    stop: impl Fn() -> bool,
) -> Result<Outcome, Error<B::Error>> {
    if !(1..=60).contains(&seconds) {
        return Err(Error::Protocol);
    }
    let generation = backend
        .begin(selection, u64::from(seconds) * 1000)
        .map_err(Error::Backend)?;
    let result = export::<B, N>(
        backend, sink, selection, generation, cadence_ns, limit, stop,
    );
    let cleanup = backend.end(generation).map_err(Error::Backend);
    match (result, cleanup) {
        (Err(error), _) => Err(error),
        (_, Err(error)) => Err(error),
        (Ok(outcome), Ok(())) => Ok(outcome),
    }
}

fn checked_info<B: Backend>(
    backend: &mut B,
    generation: u64,
) -> Result<CaptureInfo, Error<B::Error>> {
    let info = backend.info(generation).map_err(Error::Backend)?;
    if info.generation != generation || CaptureInfo::decode(&info.encode()) != Some(info) {
        return Err(Error::Protocol);
    }
    Ok(info)
}

fn emit<E>(sink: &mut impl Write, frame: Frame) -> Result<(), Error<E>> {
    let line = encode(frame).ok_or(Error::Protocol)?;
    let text = core::str::from_utf8(line.as_bytes()).map_err(|_| Error::Protocol)?;
    sink.write_str(text).map_err(|_| Error::Output)
}

fn export<B: Backend, const N: usize>(
    backend: &mut B,
    sink: &mut impl Write,
    selection: Selection,
    generation: u64,
    cadence_ns: u64,
    limit: u64,
    stop: impl Fn() -> bool,
) -> Result<Outcome, Error<B::Error>> {
    let info = checked_info(backend, generation)?;
    if info.state != 1 {
        return Err(Error::Protocol);
    }
    let (mode, target, flags) = match selection {
        Selection::Pid(pid, follow) => (Mode::Pid, pid, u64::from(follow)),
        Selection::Service(role) => (Mode::Service, u64::from(role), 0),
    };
    emit(
        sink,
        Frame::Begin(Begin {
            generation,
            mode,
            target,
            flags,
            start_ns: info.start_ns,
            deadline_ns: info.deadline_ns,
        }),
    )?;
    let final_deadline = info
        .deadline_ns
        .checked_add(5_000_000_000)
        .ok_or(Error::Protocol)?;
    let mut previous = info.start_ns;
    let mut sealed = false;
    let mut emitted = 0u64;
    let mut batch = [CaptureRecord::default(); N];
    loop {
        let now = backend.now_ns().map_err(Error::Backend)?;
        if now < previous {
            return Err(Error::Protocol);
        }
        previous = now;
        if !sealed && (now >= info.deadline_ns || stop() || emitted >= limit) {
            backend.seal(generation).map_err(Error::Backend)?;
            sealed = true;
        }
        if now >= final_deadline || emitted >= limit {
            break;
        }
        let capacity = (limit - emitted).min(N as u64) as usize;
        let batch = &mut batch[..capacity];
        let count = backend.read(generation, batch).map_err(Error::Backend)?;
        let records = batch.get(..count).ok_or(Error::Protocol)?;
        for &record in records {
            emit(sink, Frame::Event(generation, record))?;
            emitted = emitted.checked_add(1).ok_or(Error::Protocol)?;
        }
        if sealed && count == 0 {
            break;
        }
        let after = backend.now_ns().map_err(Error::Backend)?;
        if after < previous {
            return Err(Error::Protocol);
        }
        let boundary = if sealed {
            final_deadline
        } else {
            info.deadline_ns
        };
        let sleep = boundary.saturating_sub(after).min(cadence_ns);
        if sleep != 0 {
            backend.sleep_ns(sleep).map_err(Error::Backend)?;
        }
        previous = after;
    }
    let final_info = checked_info(backend, generation)?;
    if final_info.state != 2
        || final_info.start_ns != info.start_ns
        || final_info.deadline_ns != info.deadline_ns
    {
        return Err(Error::Protocol);
    }
    let full = final_info
        .cpus
        .iter()
        .try_fold(0u64, |sum, cpu| sum.checked_add(cpu.dropped_full))
        .ok_or(Error::Protocol)?;
    let end = End {
        generation,
        cut_ns: final_info.cut_ns,
        attempts: final_info.attempts,
        emitted,
        full,
        unsupported: final_info.unsupported_cpu,
        copy: final_info.copy_lost,
        coverage: final_info.coverage_miss,
        discard: final_info.pending,
        reason: if final_info.pending != 0 {
            Reason::Budget
        } else if final_info.cut_ns < final_info.deadline_ns {
            Reason::Stop
        } else {
            Reason::Deadline
        },
    };
    emit(sink, Frame::End(end))?;
    Ok(if end.accounted_holes() == Some(0) && end.coverage == 0 {
        Outcome::Clean
    } else {
        Outcome::Lossy
    })
}

#[cfg(test)]
#[path = "capture_live_ut.rs"]
mod tests;
