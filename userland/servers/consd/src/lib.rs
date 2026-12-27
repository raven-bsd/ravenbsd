// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host-testable console multiplexer for `consd`.
//!
//! `tty:console` keeps the same line discipline and scheme contract; this module only decides
//! which input byte sources feed the discipline and which output sinks receive the echo and the
//! server's writes. UART is the built-in fallback, a keyboard source can be added, and output is
//! fanned out to every live sink (UART and, when present, a framebuffer text sink).

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

use raven_tty_core::{
    Discipline, Event, Mode, Output, Settings, TerminalModeParser, TerminalModes, Termios,
};

/// Largest amount of backpressured output retained per sink.
pub const MAX_PENDING: usize = 64 * 1024;

/// Largest sink write issued synchronously by [`Multiplexer::write_all`].
///
/// The kernel `DEBUG_WRITE` syscall rejects a transfer above 4096 bytes
/// (`kernel/src/syscall/basic.rs`), so a larger queued burst stays for the flusher.
pub const MAX_WRITE_BURST: usize = 4096;

/// Start a second keyboard reader only for an explicit service argument.
/// The Bluetooth provider independently checks the launcher's exact grant.
pub fn bluetooth_input<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    args.skip(1).any(|arg| arg == "btkbd")
}

/// A byte input source.
pub trait ConsoleInput: Send {
    /// Read available bytes. `WouldBlock` means no byte is ready; `EndOfFile`/`Closed` retire the
    /// source from the multiplexer.
    fn read(&mut self, out: &mut [u8]) -> Result<usize, InputError>;
}

/// A byte output sink.
pub trait ConsoleOutput: Send {
    /// Write bytes; a partial count or [`OutputError::Full`] is backpressure.
    fn write(&mut self, bytes: &[u8]) -> Result<usize, OutputError>;
}

/// Console input failure classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputError {
    /// No bytes are ready now.
    WouldBlock,
    /// The device/source reached end of input.
    EndOfFile,
    /// The device/source is gone.
    Closed,
    /// A transport error; the source is retired.
    Io,
}

/// Console output failure classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputError {
    /// The sink's bounded queue is full; retry later.
    Full,
    /// The sink is gone and is retired.
    Closed,
    /// A transport error; the sink is retired.
    Io,
}

/// The single output path `consd` attaches at startup.
///
/// The userspace `fb:console` provider is the primary sink: it emits through `DEBUG_WRITE`, so
/// the same stream reaches HDMI and UART exactly once. UART is the fallback when the provider is
/// absent or lost; keeping both live would duplicate every console byte on the UART.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputPlan {
    /// Attach the direct UART sink.
    pub uart: bool,
    /// Attach the `fb:console` scheme sink.
    pub framebuffer: bool,
}

/// Choose the startup output path from provider availability.
#[must_use]
pub fn initial_output_plan(framebuffer_present: bool) -> OutputPlan {
    OutputPlan {
        uart: !framebuffer_present,
        framebuffer: framebuffer_present,
    }
}

/// Whether a lost provider sink requires attaching the UART fallback.
#[must_use]
pub fn attach_uart_fallback(live_outputs: usize, uart_attached: bool) -> bool {
    live_outputs == 0 && !uart_attached
}

struct OutputChannel {
    sink: Box<dyn ConsoleOutput>,
    pending: VecDeque<u8>,
    closed: bool,
}

impl OutputChannel {
    fn new(sink: Box<dyn ConsoleOutput>) -> Self {
        Self {
            sink,
            pending: VecDeque::new(),
            closed: false,
        }
    }
}

/// The multiplexed console state behind `tty:console`.
pub struct Multiplexer {
    discipline: Discipline,
    ready: VecDeque<u8>,
    interrupt: bool,
    eof: bool,
    write_allowed: bool,
    inputs: Vec<Box<dyn ConsoleInput>>,
    outputs: Vec<OutputChannel>,
    terminal_modes: TerminalModeParser,
    terminal_modes_changed: bool,
}

impl Default for Multiplexer {
    fn default() -> Self {
        Self::new()
    }
}

impl Multiplexer {
    /// An empty multiplexer with the default canonical/echo discipline.
    pub const fn new() -> Self {
        Self {
            discipline: Discipline::new(),
            ready: VecDeque::new(),
            interrupt: false,
            eof: false,
            write_allowed: true,
            inputs: Vec::new(),
            outputs: Vec::new(),
            terminal_modes: TerminalModeParser::new(),
            terminal_modes_changed: false,
        }
    }

    /// Add an input source and return its index.
    pub fn add_input(&mut self, input: Box<dyn ConsoleInput>) -> usize {
        let index = self.inputs.len();
        self.inputs.push(input);
        index
    }

    /// Add an output sink and return its index.
    pub fn add_output(&mut self, output: Box<dyn ConsoleOutput>) -> usize {
        let index = self.outputs.len();
        self.outputs.push(OutputChannel::new(output));
        index
    }

    /// Number of live input sources.
    pub fn input_count(&self) -> usize {
        self.inputs.len()
    }

    /// Number of live output sinks.
    pub fn output_count(&self) -> usize {
        self.outputs
            .iter()
            .filter(|channel| !channel.closed)
            .count()
    }

    /// Current line settings.
    pub fn settings(&self) -> Settings {
        self.discipline.settings()
    }

    /// Apply new settings, dropping a partially edited line on a mode change.
    pub fn set_settings(&mut self, settings: Settings) -> usize {
        let discarded = self.discipline.set_settings(settings);
        if discarded > 0 {
            self.ready.clear();
            self.eof = false;
        }
        discarded
    }

    /// The complete current terminal attribute record.
    #[must_use]
    pub fn termios(&self) -> Termios {
        self.discipline.termios()
    }

    /// Install a complete terminal attribute record, dropping a partially edited line on a
    /// mode change.
    pub fn set_termios(&mut self, termios: Termios) -> usize {
        let discarded = self.discipline.set_termios(termios);
        if discarded > 0 {
            self.ready.clear();
            self.eof = false;
        }
        discarded
    }

    /// Drop buffered input and pending interrupts, returning the number of discarded bytes.
    ///
    /// A terminal flush is the handoff/cancel boundary: a `^C` latched for the old reader must
    /// not immediately cancel the next process that reads the shared console.
    pub fn flush(&mut self) -> u32 {
        let pending = self.discipline.flush() + self.ready.len();
        self.ready.clear();
        self.interrupt = false;
        self.eof = false;
        u32::try_from(pending).unwrap_or(u32::MAX)
    }

    /// Current application cursor/keypad modes selected by terminal output.
    #[must_use]
    pub const fn terminal_modes(&self) -> TerminalModes {
        self.terminal_modes.modes()
    }

    /// Take a pending terminal-mode change for propagation to keyboard owners.
    pub fn take_terminal_modes_changed(&mut self) -> Option<TerminalModes> {
        if !self.terminal_modes_changed {
            return None;
        }
        self.terminal_modes_changed = false;
        Some(self.terminal_modes.modes())
    }

    /// Whether a reader can write to the console.
    pub fn write_allowed(&self) -> bool {
        self.write_allowed
    }

    /// Set the reader write permission.
    pub fn set_write_allowed(&mut self, allowed: bool) {
        self.write_allowed = allowed;
    }

    /// Consume one pending interrupt, if any.
    pub fn take_interrupt(&mut self) -> bool {
        let interrupt = self.interrupt;
        self.interrupt = false;
        interrupt
    }

    /// Whether all input sources have ended.
    pub fn eof(&self) -> bool {
        self.eof
    }

    /// Whether a scheme `READ` has bytes ready.
    pub fn has_ready(&self) -> bool {
        !self.ready.is_empty()
    }

    /// Mark the input side as ended (the reader thread lost its last source).
    pub fn mark_eof(&mut self) {
        self.eof = true;
    }

    /// Move ready bytes into `buffer`.
    ///
    /// In canonical mode a single read returns at most one complete line. A reader that stops at
    /// the first newline must not have the following line silently removed from the shared queue;
    /// login/getty hand the console between processes, so a read spanning two lines would lose
    /// the second line at that handoff. Raw mode still returns every available byte.
    pub fn take(&mut self, buffer: &mut [u8]) -> usize {
        let queued = if self.discipline.settings().mode == Mode::Canonical {
            self.ready
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(self.ready.len(), |index| index.saturating_add(1))
        } else {
            self.ready.len()
        };
        let count = buffer.len().min(queued);
        for slot in buffer.iter_mut().take(count) {
            if let Some(byte) = self.ready.pop_front() {
                *slot = byte;
            }
        }
        count
    }

    /// Feed bytes from a backend reader thread and fan the echo out.
    ///
    /// Returns true when the read side became ready or an event was latched.
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let mut output = Output::default();
        self.discipline.feed(bytes, &mut output);
        for line in &output.lines {
            self.ready.extend(line.iter().copied());
        }
        self.ready.extend(output.data.iter().copied());
        for event in &output.events {
            match event {
                Event::Interrupt => self.interrupt = true,
                Event::EndOfFile => self.eof = true,
            }
        }
        // Echo and fan-out are best effort: a disappeared sink must not stop the discipline.
        let _ = self.write_all(&output.echo);
        !output.lines.is_empty() || !output.data.is_empty() || !output.events.is_empty()
    }

    /// Poll every input once. Returns the number of bytes fed.
    pub fn pump(&mut self) -> usize {
        let mut fed = 0usize;
        let mut index = 0usize;
        while index < self.inputs.len() {
            let mut buffer = [0u8; 256];
            match self.inputs[index].read(&mut buffer) {
                Ok(0)
                | Err(InputError::EndOfFile)
                | Err(InputError::Closed)
                | Err(InputError::Io) => {
                    self.inputs.remove(index);
                    if self.inputs.is_empty() {
                        self.eof = true;
                    }
                }
                Ok(count) => {
                    let count = count.min(buffer.len());
                    self.feed(&buffer[..count]);
                    fed = fed.saturating_add(count);
                    index += 1;
                }
                Err(InputError::WouldBlock) => {
                    index += 1;
                }
            }
        }
        fed
    }

    /// Apply the console's output flags and enqueue one client write.
    ///
    /// Direct `tty:console` writers pass through `OPOST`/`ONLCR` here, matching the line
    /// discipline used by the session PTY. Line-discipline echo is already formatted and uses
    /// [`Self::write_all`] directly so it is not translated twice.
    ///
    /// Returns the number of original client bytes consumed.
    ///
    /// # Errors
    ///
    /// The sink admission errors from [`Self::write_all`].
    pub fn write_output(&mut self, bytes: &[u8]) -> Result<usize, OutputError> {
        let mut processed = Vec::new();
        self.discipline.process_output(bytes, &mut processed);
        self.write_all(&processed)?;
        Ok(bytes.len())
    }

    /// Enqueue one write and drain it before returning.
    ///
    /// The caller holds the console lock for the whole call, so a complete scheme `WRITE`
    /// reaches the sink under one lock hold and, at or below [`MAX_WRITE_BURST`], in one
    /// `DEBUG_WRITE`. That is the FreeBSD `ttydisc_write` shape: the user buffer is drained
    /// before `write` returns, so another console writer cannot land inside the frame. Bytes
    /// a full sink rejects, or a burst above the kernel transfer cap, stay queued for the
    /// flusher thread. Returns the number of bytes accepted; `Closed` when no sink is live,
    /// `Full` when a sink's bounded queue would overflow.
    pub fn write_all(&mut self, bytes: &[u8]) -> Result<usize, OutputError> {
        if !self.outputs.iter().any(|channel| !channel.closed) {
            return Err(OutputError::Closed);
        }
        if bytes.len() > MAX_PENDING
            || self
                .outputs
                .iter()
                .any(|channel| !channel.closed && channel.pending.len() + bytes.len() > MAX_PENDING)
        {
            return Err(OutputError::Full);
        }
        if self.terminal_modes.feed(bytes) {
            self.terminal_modes_changed = true;
        }
        for channel in &mut self.outputs {
            if !channel.closed {
                channel.pending.extend(bytes.iter().copied());
            }
        }
        // A drain failure only retires a dead sink or leaves a full sink's bytes for the
        // flusher; the write itself was accepted into the queues above.
        let _ = self.flush_outputs_budget(bytes.len().min(MAX_WRITE_BURST));
        Ok(bytes.len())
    }

    /// Bytes still queued for at least one live sink.
    pub fn pending_len(&self) -> usize {
        self.outputs
            .iter()
            .filter(|channel| !channel.closed)
            .map(|channel| channel.pending.len())
            .sum()
    }

    /// Retry every sink's pending bytes. Full sinks stay queued; closed sinks are removed.
    ///
    /// `budget` bounds the bytes written to the sinks in this call so the flusher can release
    /// the console lock between short UART bursts.
    ///
    /// Returns true when at least one sink still has pending bytes.
    pub fn flush_outputs_budget(&mut self, budget: usize) -> Result<bool, OutputError> {
        let mut remaining = budget;
        let mut first_error = None;
        let mut more = false;
        for channel in &mut self.outputs {
            while !channel.closed && !channel.pending.is_empty() && remaining > 0 {
                channel.pending.make_contiguous();
                let (slice, _) = channel.pending.as_slices();
                let cap = slice.len().min(remaining);
                let Some(chunk) = slice.get(..cap) else {
                    break;
                };
                match channel.sink.write(chunk) {
                    Ok(count) if count > 0 => {
                        let count = count.min(channel.pending.len());
                        channel.pending.drain(..count);
                        remaining = remaining.saturating_sub(count);
                    }
                    Ok(_) | Err(OutputError::Full) => {
                        if first_error.is_none() {
                            first_error = Some(OutputError::Full);
                        }
                        break;
                    }
                    Err(error) => {
                        channel.closed = true;
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                        break;
                    }
                }
            }
            if !channel.closed && !channel.pending.is_empty() {
                more = true;
            }
        }
        self.outputs.retain(|channel| !channel.closed);
        match first_error {
            Some(error) => Err(error),
            None => Ok(more),
        }
    }

    /// Drain every sink without a budget (host tests and shutdown paths).
    pub fn flush_outputs(&mut self) -> Result<(), OutputError> {
        loop {
            match self.flush_outputs_budget(usize::MAX) {
                Ok(false) => return Ok(()),
                Ok(true) => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(test)]
#[path = "lib_ut.rs"]
mod tests;
