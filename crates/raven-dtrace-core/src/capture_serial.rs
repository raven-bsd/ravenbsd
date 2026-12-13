// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded, allocation-free serial interchange for DTrace capture V1.

use core::fmt::{self, Write};

use super::capture::{CaptureRecord, RECORD_BYTES};

/// Maximum line length, including the line terminator.
pub const LINE_BYTES: usize = 256;

/// The filter that seeded a capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// One PID, optionally including direct children.
    Pid,
    /// The live owner of an allowlisted scheme.
    Service,
    /// The storage-only boot preset.
    Boot,
}

/// Why an exporter stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Recording reached its lease deadline.
    Deadline,
    /// The owner sealed before its deadline.
    Stop,
    /// Some retained events did not fit in the export budget.
    Budget,
}

/// The BEGIN envelope, before any serial event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)] // Named wire fields documented with the V1 grammar.
pub struct Begin {
    pub generation: u64,
    pub mode: Mode,
    pub target: u64,
    pub flags: u64,
    pub start_ns: u64,
    pub deadline_ns: u64,
}

/// The sealed END envelope, including loss accounting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct End {
    pub generation: u64,
    pub cut_ns: u64,
    pub attempts: u64,
    pub emitted: u64,
    pub full: u64,
    pub unsupported: u64,
    pub copy: u64,
    pub coverage: u64,
    pub discard: u64,
    pub reason: Reason,
}

/// A checked V1 serial frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// Capture header.
    Begin(Begin),
    /// A record and its capture generation.
    Event(u64, CaptureRecord),
    /// Capture footer.
    End(End),
}

/// A complete encoded serial line.
pub struct Line {
    bytes: [u8; LINE_BYTES],
    len: usize,
}

impl Line {
    /// Return the line including LF, for one debug-console write.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or(&[])
    }
}

impl Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let next = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
        self.bytes
            .get_mut(self.len..next)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.len = next;
        Ok(())
    }
}

impl Begin {
    fn valid(self) -> bool {
        valid_generation(self.generation)
            && self.start_ns < self.deadline_ns
            && match self.mode {
                Mode::Pid => self.target != 0 && self.flags <= 1,
                Mode::Service => (1..=5).contains(&self.target) && self.flags == 0,
                Mode::Boot => self.target == 0 && self.flags == 0,
            }
    }
}

impl End {
    /// Return the count of sequence holes accounted for by producer/export losses.
    #[must_use]
    pub fn accounted_holes(self) -> Option<u64> {
        self.full
            .checked_add(self.unsupported)?
            .checked_add(self.copy)?
            .checked_add(self.discard)
    }

    fn valid(self) -> bool {
        valid_generation(self.generation)
            && (self.discard != 0) == (self.reason == Reason::Budget)
            && self
                .accounted_holes()
                .and_then(|n| n.checked_add(self.emitted))
                == Some(self.attempts)
    }
}

fn valid_generation(generation: u64) -> bool {
    (1..=i64::MAX as u64).contains(&generation)
}

/// Why a trace-looking line cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Too long or not terminated.
    Line,
    /// An unsupported trace interchange version.
    Version,
    /// Incorrect checksum.
    Checksum,
    /// Invalid grammar, record, or footer arithmetic.
    Fields,
}

/// Encode one complete frame.
#[must_use]
pub fn encode(frame: Frame) -> Option<Line> {
    let mut line = Line {
        bytes: [0; LINE_BYTES],
        len: 0,
    };
    match frame {
        Frame::Begin(b) if b.valid() => {
            let mode = match b.mode {
                Mode::Pid => "pid",
                Mode::Service => "service",
                Mode::Boot => "boot",
            };
            write!(
                line,
                "DTR1 BEGIN {} {mode} {} {} {} {}",
                b.generation, b.target, b.flags, b.start_ns, b.deadline_ns
            )
            .ok()?;
        }
        Frame::Event(generation, event) if valid_generation(generation) && event.valid() => {
            write!(line, "DTR1 EV {generation} ").ok()?;
            for byte in event.encode() {
                write!(line, "{byte:02x}").ok()?;
            }
        }
        Frame::End(e) if e.valid() => {
            let reason = match e.reason {
                Reason::Deadline => "deadline",
                Reason::Stop => "stop",
                Reason::Budget => "budget",
            };
            write!(
                line,
                "DTR1 END {} {} {} {} {} {} {} {} {} {reason}",
                e.generation,
                e.cut_ns,
                e.attempts,
                e.emitted,
                e.full,
                e.unsupported,
                e.copy,
                e.coverage,
                e.discard
            )
            .ok()?;
        }
        _ => return None,
    }
    let check = checksum(line.as_bytes());
    writeln!(line, " {check:08x}").ok()?;
    Some(line)
}

/// Encode a console frame with a leading line boundary in the same write.
///
/// Interactive prompts and asynchronous diagnostics need not end in LF. The
/// separator keeps them outside the checksummed frame without teaching the
/// strict decoder to discard arbitrary prefixes. The fixed write bound stays
/// unchanged.
#[must_use]
pub fn encode_console(frame: Frame) -> Option<Line> {
    let mut line = encode(frame)?;
    let next = line.len.checked_add(1)?;
    if next > LINE_BYTES {
        return None;
    }
    line.bytes.copy_within(..line.len, 1);
    line.bytes[0] = b'\n';
    line.len = next;
    Some(line)
}

/// Decode one complete line, ignoring non-trace console output.
pub fn parse(line: &[u8]) -> Result<Option<Frame>, ParseError> {
    if !line
        .strip_prefix(b"DTR")
        .and_then(|tail| tail.first())
        .is_some_and(u8::is_ascii_digit)
    {
        return Ok(None);
    }
    if line.len() > LINE_BYTES {
        return Err(ParseError::Line);
    }
    let line = line.strip_suffix(b"\n").ok_or(ParseError::Line)?;
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if !line.starts_with(b"DTR1 ") {
        return Err(ParseError::Version);
    }
    let text = core::str::from_utf8(line).map_err(|_| ParseError::Fields)?;
    let (body, check) = text.rsplit_once(' ').ok_or(ParseError::Fields)?;
    if check.len() != 8 || hex_word(check.as_bytes()) != Some(checksum(body.as_bytes())) {
        return Err(ParseError::Checksum);
    }
    parse_body(body).map(Some).ok_or(ParseError::Fields)
}

fn parse_body(body: &str) -> Option<Frame> {
    let mut tokens = body.strip_prefix("DTR1 ")?.split(' ');
    let kind = tokens.next()?;
    let generation = decimal(tokens.next()?)?;
    if !valid_generation(generation) {
        return None;
    }
    let frame = match kind {
        "BEGIN" => {
            let mode = match tokens.next()? {
                "pid" => Mode::Pid,
                "service" => Mode::Service,
                "boot" => Mode::Boot,
                _ => return None,
            };
            let mut num = || decimal(tokens.next()?);
            let b = Begin {
                generation,
                mode,
                target: num()?,
                flags: num()?,
                start_ns: num()?,
                deadline_ns: num()?,
            };
            b.valid().then_some(Frame::Begin(b))?
        }
        "EV" => Frame::Event(generation, record_hex(tokens.next()?.as_bytes())?),
        "END" => {
            let mut num = || decimal(tokens.next()?);
            let e = End {
                generation,
                cut_ns: num()?,
                attempts: num()?,
                emitted: num()?,
                full: num()?,
                unsupported: num()?,
                copy: num()?,
                coverage: num()?,
                discard: num()?,
                reason: match tokens.next()? {
                    "deadline" => Reason::Deadline,
                    "stop" => Reason::Stop,
                    "budget" => Reason::Budget,
                    _ => return None,
                },
            };
            e.valid().then_some(Frame::End(e))?
        }
        _ => return None,
    };
    tokens.next().is_none().then_some(frame)
}

fn decimal(token: &str) -> Option<u64> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse().ok()
}

fn hex_word(bytes: &[u8]) -> Option<u32> {
    bytes.iter().try_fold(0u32, |acc, b| {
        let nibble = match b {
            b'0'..=b'9' => b.checked_sub(b'0')?,
            b'a'..=b'f' => b.checked_sub(b'a')?.checked_add(10)?,
            _ => return None,
        };
        Some((acc << 4) | u32::from(nibble))
    })
}

fn record_hex(hex: &[u8]) -> Option<CaptureRecord> {
    if hex.len() != RECORD_BYTES * 2 {
        return None;
    }
    let mut bytes = [0; RECORD_BYTES];
    for (out, pair) in bytes.iter_mut().zip(hex.chunks_exact(2)) {
        *out = u8::try_from(hex_word(pair)?).ok()?;
    }
    CaptureRecord::decode(&bytes)
}

/// CRC-32/ISO-HDLC over the ASCII body, excluding the space and check token.
#[must_use]
pub fn checksum(body: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in body {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

#[cfg(test)]
#[path = "capture_serial_ut.rs"]
mod tests;
