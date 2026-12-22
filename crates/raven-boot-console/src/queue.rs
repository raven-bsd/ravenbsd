// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded boot-output transport. The caller supplies locking and worker wakeups.
//!
//! Records remain intact until both independent consumers have copied them. Closing admission
//! precedes draining; synchronous output is permitted only after both consumers acknowledge their
//! final hardware flush. Nothing here parses text, paints pixels, polls hardware or allocates.

/// Console consumer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sink {
    /// HDMI terminal parser/painter.
    Display = 0,
    /// Serial transmitter.
    Uart = 1,
}

/// Payload interpretation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A diagnostic body, formatted by the consumer using its captured timestamp.
    Diagnostic(raven_cmdline::LogLevel),
    /// Unmodified terminal bytes.
    Raw,
}

/// Boot-to-interactive ownership state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Producers may append; consumers own the hardware.
    Boot,
    /// Admission closed; consumers must finish and acknowledge.
    Draining,
    /// Consumers relinquished hardware; ordinary console writes are synchronous.
    Synchronous,
}

/// Failed admission never stores a partial record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueError {
    /// Space remains owned by one or both consumers.
    Full,
    /// Handoff has closed asynchronous admission.
    Closed,
    /// The record length cannot be represented.
    TooLarge,
}

/// Empty-to-nonempty transitions, for coalesced worker wakeups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wake {
    /// Wake the display consumer.
    pub display: bool,
    /// Wake the UART consumer.
    pub uart: bool,
}

/// Metadata of one copied record.
pub struct Record {
    /// Payload interpretation.
    pub kind: Kind,
    /// Producer timestamp, in milliseconds.
    pub ms: u64,
    /// Number of bytes copied into the destination.
    pub len: usize,
}

const HEADER: usize = 11;
const RAW_TAG: u8 = u8::MAX;
/// Largest payload copied by a consumer on its bounded kernel stack.
pub const MAX_PAYLOAD: usize = 4096;

/// Allocation-free FIFO with two independent read positions.
pub struct BootQueue<const N: usize> {
    bytes: [u8; N],
    write: u64,
    read: [u64; 2],
    done: [bool; 2],
    phase: Phase,
    dropped: u64,
}

impl<const N: usize> Default for BootQueue<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> BootQueue<N> {
    /// Empty transport, initially owned by the boot consumers.
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            write: 0,
            read: [0; 2],
            done: [false; 2],
            phase: Phase::Boot,
            dropped: 0,
        }
    }

    /// Current ownership phase.
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// Diagnostics omitted from presentation due to overload.
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Whether this consumer still has a record to copy.
    pub fn pending(&self, sink: Sink) -> bool {
        self.read[sink as usize] != self.write
    }

    /// Whether a record of this length can be admitted without waiting for either consumer.
    pub fn room(&self, len: usize) -> bool {
        if len > MAX_PAYLOAD {
            return false;
        }
        let Some(size) = HEADER.checked_add(len) else {
            return false;
        };
        size <= N && self.write - self.read[0].min(self.read[1]) <= (N - size) as u64
    }

    /// Diagnostics can be discarded on overload; raw writers must retry or report backpressure.
    /// Neither case overwrites bytes still needed by a consumer.
    pub fn push(&mut self, kind: Kind, ms: u64, body: &[u8]) -> Result<Wake, QueueError> {
        if self.phase != Phase::Boot {
            return Err(QueueError::Closed);
        }
        if body.len() > MAX_PAYLOAD {
            return Err(QueueError::TooLarge);
        }
        let len = u16::try_from(body.len()).map_err(|_| QueueError::TooLarge)?;
        let size = HEADER + usize::from(len);
        if !self.room(body.len()) {
            if matches!(kind, Kind::Diagnostic(_)) {
                self.dropped = self.dropped.saturating_add(1);
            }
            return Err(QueueError::Full);
        }
        let end = self
            .write
            .checked_add(size as u64)
            .ok_or(QueueError::TooLarge)?;
        let wake = Wake {
            display: !self.pending(Sink::Display),
            uart: !self.pending(Sink::Uart),
        };
        let mut header = [0; HEADER];
        header[0] = match kind {
            Kind::Diagnostic(level) => level as u8,
            Kind::Raw => RAW_TAG,
        };
        header[1..9].copy_from_slice(&ms.to_le_bytes());
        header[9..11].copy_from_slice(&len.to_le_bytes());
        for (offset, byte) in header.iter().chain(body).copied().enumerate() {
            self.bytes[((self.write + offset as u64) % N as u64) as usize] = byte;
        }
        self.write = end;
        Ok(wake)
    }

    /// Copy while locked; the caller interprets and transmits only after releasing its lock.
    /// A short destination leaves the record untouched.
    pub fn pop(&mut self, sink: Sink, out: &mut [u8]) -> Option<Record> {
        if !self.pending(sink) {
            return None;
        }
        let start = self.read[sink as usize];
        let byte = |offset: usize| self.bytes[((start + offset as u64) % N as u64) as usize];
        let len = usize::from(u16::from_le_bytes([byte(9), byte(10)]));
        let destination = out.get_mut(..len)?;
        let ms = u64::from_le_bytes(core::array::from_fn(|i| byte(i + 1)));
        use raven_cmdline::LogLevel;
        let kind = match byte(0) {
            RAW_TAG => Kind::Raw,
            tag if tag == LogLevel::Error as u8 => Kind::Diagnostic(LogLevel::Error),
            tag if tag == LogLevel::Warn as u8 => Kind::Diagnostic(LogLevel::Warn),
            tag if tag == LogLevel::Info as u8 => Kind::Diagnostic(LogLevel::Info),
            tag if tag == LogLevel::Debug as u8 => Kind::Diagnostic(LogLevel::Debug),
            _ => unreachable!("invalid boot console record tag"),
        };
        for (offset, slot) in destination.iter_mut().enumerate() {
            *slot = byte(HEADER + offset);
        }
        self.read[sink as usize] = start + (HEADER + len) as u64;
        Some(Record { kind, ms, len })
    }

    /// Close admission once; repeated calls leave the phase unchanged.
    pub fn close(&mut self) -> bool {
        if self.phase != Phase::Boot {
            return false;
        }
        self.phase = Phase::Draining;
        true
    }

    /// Call only after flushing the final separator to this consumer's hardware.
    pub fn complete(&mut self, sink: Sink) -> bool {
        if self.phase == Phase::Boot || self.pending(sink) {
            return false;
        }
        self.done[sink as usize] = true;
        if self.done.iter().all(|done| *done) {
            self.phase = Phase::Synchronous;
        }
        true
    }
}
