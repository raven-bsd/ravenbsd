// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the console multiplexer.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::*;
use raven_tty_core::{Mode, Settings};

#[derive(Default)]
struct InputState {
    bytes: VecDeque<u8>,
    closed: bool,
}

struct MockInput {
    state: Arc<Mutex<InputState>>,
}

impl MockInput {
    fn new(bytes: &[u8]) -> (Box<Self>, Arc<Mutex<InputState>>) {
        let state = Arc::new(Mutex::new(InputState {
            bytes: bytes.iter().copied().collect(),
            closed: false,
        }));
        (
            Box::new(Self {
                state: Arc::clone(&state),
            }),
            state,
        )
    }
}

impl ConsoleInput for MockInput {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, InputError> {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return Err(InputError::EndOfFile);
        }
        if state.bytes.is_empty() {
            return Err(InputError::WouldBlock);
        }
        let count = out.len().min(state.bytes.len());
        for slot in out.iter_mut().take(count) {
            *slot = state.bytes.pop_front().unwrap_or(0);
        }
        Ok(count)
    }
}

#[derive(Default)]
struct OutputState {
    log: Vec<u8>,
    capacity: usize,
    closed: bool,
    /// Sink invocations, one per console-lock hold the flusher or a writer takes.
    writes: usize,
}

struct MockOutput {
    state: Arc<Mutex<OutputState>>,
}

impl MockOutput {
    fn new(capacity: usize) -> (Box<Self>, Arc<Mutex<OutputState>>) {
        let state = Arc::new(Mutex::new(OutputState {
            log: Vec::new(),
            capacity,
            closed: false,
            writes: 0,
        }));
        (
            Box::new(Self {
                state: Arc::clone(&state),
            }),
            state,
        )
    }
}

impl ConsoleOutput for MockOutput {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, OutputError> {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return Err(OutputError::Closed);
        }
        state.writes += 1;
        if state.capacity == 0 {
            return Err(OutputError::Full);
        }
        let count = bytes.len().min(state.capacity);
        state.log.extend_from_slice(&bytes[..count]);
        state.capacity -= count;
        Ok(count)
    }
}

fn take(multiplexer: &mut Multiplexer, len: usize) -> Vec<u8> {
    let mut buffer = vec![0u8; len];
    let count = multiplexer.take(&mut buffer);
    buffer.truncate(count);
    buffer
}

#[test]
fn uart_only_echoes_and_delivers_a_canonical_line() {
    let mut console = Multiplexer::new();
    let (input, _input_state) = MockInput::new(b"hi\n");
    console.add_input(input);
    let (output, state) = MockOutput::new(64);
    console.add_output(output);

    assert_eq!(console.pump(), 3);
    assert_eq!(take(&mut console, 8), b"hi\n");
    console.flush_outputs().unwrap();
    assert_eq!(state.lock().unwrap().log, b"hi\r\n");
}

#[test]
fn bluetooth_keyboard_requires_explicit_opt_in() {
    for arg in ["consd", "kbd", "btkbd-off", "btkbd:console", "--btkbd"] {
        assert!(!super::bluetooth_input(["consd", arg].into_iter()));
    }
    assert!(!super::bluetooth_input(["btkbd"].into_iter()));
    assert!(super::bluetooth_input(["consd", "btkbd"].into_iter()));
}

#[test]
fn keyboard_only_is_the_same_line_source() {
    let mut console = Multiplexer::new();
    let (input, _input_state) = MockInput::new(b"kbd\n");
    console.add_input(input);
    let (output, state) = MockOutput::new(64);
    console.add_output(output);

    console.pump();
    assert_eq!(take(&mut console, 8), b"kbd\n");
    console.flush_outputs().unwrap();
    assert_eq!(state.lock().unwrap().log, b"kbd\r\n");
}

#[test]
fn output_tracks_application_cursor_and_keypad_modes() {
    let mut console = Multiplexer::new();
    let (output, _state) = MockOutput::new(1024);
    console.add_output(output);

    assert_eq!(console.terminal_modes(), TerminalModes::NORMAL);
    assert_eq!(console.take_terminal_modes_changed(), None);
    assert_eq!(console.write_all(b"\x1b[?1h"), Ok(5));
    assert!(console.terminal_modes().application_cursor);
    assert_eq!(
        console.take_terminal_modes_changed(),
        Some(TerminalModes {
            application_cursor: true,
            application_keypad: false,
        })
    );
    assert_eq!(console.take_terminal_modes_changed(), None);

    // Split output preserves parser state, and duplicate mode bytes are not reported again.
    assert_eq!(console.write_all(b"\x1b"), Ok(1));
    assert_eq!(console.write_all(b"="), Ok(1));
    assert_eq!(
        console.take_terminal_modes_changed(),
        Some(TerminalModes {
            application_cursor: true,
            application_keypad: true,
        })
    );
    assert_eq!(console.write_all(b"\x1b="), Ok(2));
    assert_eq!(console.take_terminal_modes_changed(), None);
    assert_eq!(console.write_all(b"\x1b[?1l\x1b>"), Ok(7));
    assert_eq!(console.terminal_modes(), TerminalModes::NORMAL);
    assert_eq!(
        console.take_terminal_modes_changed(),
        Some(TerminalModes::NORMAL)
    );
}

#[test]
fn failed_output_writes_do_not_change_terminal_modes() {
    let mut console = Multiplexer::new();
    assert_eq!(
        console.write_all(b"\x1b[?1h"),
        Err(OutputError::Closed)
    );
    assert_eq!(console.terminal_modes(), TerminalModes::NORMAL);
    assert_eq!(console.take_terminal_modes_changed(), None);
}

#[test]
fn echo_bytes_are_parsed_as_output() {
    let mut console = Multiplexer::new();
    let (output, _state) = MockOutput::new(1024);
    console.add_output(output);
    console.feed(b"\x1b=");
    assert!(console.terminal_modes().application_keypad);
    assert!(console.take_terminal_modes_changed().is_some());
}

#[test]
fn both_inputs_feed_one_discipline_in_source_order() {
    let mut console = Multiplexer::new();
    let (uart, _uart_state) = MockInput::new(b"a\n");
    let (keyboard, _keyboard_state) = MockInput::new(b"b\n");
    console.add_input(uart);
    console.add_input(keyboard);
    let (output, state) = MockOutput::new(64);
    console.add_output(output);

    console.pump();
    assert_eq!(take(&mut console, 8), b"a\n");
    assert_eq!(take(&mut console, 8), b"b\n");
    console.flush_outputs().unwrap();
    assert_eq!(state.lock().unwrap().log, b"a\r\nb\r\n");
}

#[test]
fn full_raw_termios_forwards_ctrl_c_as_data() {
    let mut console = Multiplexer::new();
    let mut termios = raven_tty_core::Termios::sane();
    termios.make_raw();
    let _ = console.set_termios(termios);
    assert_eq!(console.termios(), termios);
    assert!(console.feed(b"\x03"));
    assert!(!console.take_interrupt());
    assert_eq!(take(&mut console, 8), b"\x03");
}

#[test]
fn canonical_echo_backspace_and_raw_mode_are_preserved() {
    let mut console = Multiplexer::new();
    console.feed(b"ab\x08\n");
    assert_eq!(take(&mut console, 8), b"a\n");

    let discarded = console.set_settings(Settings {
        mode: Mode::Raw,
        echo: true,
    });
    assert_eq!(discarded, 0);
    console.feed(b"raw");
    assert_eq!(take(&mut console, 8), b"raw");
}

#[test]
fn output_is_fanned_out_once_per_sink() {
    let mut console = Multiplexer::new();
    let (uart, uart_state) = MockOutput::new(64);
    let (framebuffer, framebuffer_state) = MockOutput::new(64);
    console.add_output(uart);
    console.add_output(framebuffer);

    assert_eq!(console.write_all(b"login: "), Ok(7));
    // The write drains synchronously; one sink is live in production, so its whole burst is
    // one sink call under the console-lock hold.
    assert_eq!(uart_state.lock().unwrap().log, b"login: ");
    console.flush_outputs().unwrap();
    assert_eq!(uart_state.lock().unwrap().log, b"login: ");
    assert_eq!(framebuffer_state.lock().unwrap().log, b"login: ");
    assert_eq!(
        uart_state.lock().unwrap().log.len(),
        7,
        "no duplicate prompt"
    );
    assert_eq!(
        framebuffer_state.lock().unwrap().log.len(),
        7,
        "no duplicate prompt"
    );
}

#[test]
fn direct_console_writes_honour_opost_while_echo_is_translated_once() {
    let mut console = Multiplexer::new();
    let (output, state) = MockOutput::new(64);
    console.add_output(output);

    assert_eq!(console.write_output(b"line\n"), Ok(5));
    console.flush_outputs().unwrap();
    assert_eq!(state.lock().unwrap().log, b"line\r\n");

    console.feed(b"hi\n");
    console.flush_outputs().unwrap();
    assert_eq!(state.lock().unwrap().log, b"line\r\nhi\r\n");

    let mut raw = raven_tty_core::Termios::sane();
    raw.make_raw();
    let _ = console.set_termios(raw);
    assert_eq!(console.write_output(b"raw\n"), Ok(4));
    console.flush_outputs().unwrap();
    assert_eq!(state.lock().unwrap().log, b"line\r\nhi\r\nraw\n");
}

#[test]
fn repeated_prompts_are_not_duplicated_by_fanout() {
    let mut console = Multiplexer::new();
    let (uart, uart_state) = MockOutput::new(64);
    let (framebuffer, framebuffer_state) = MockOutput::new(64);
    console.add_output(uart);
    console.add_output(framebuffer);

    console.write_all(b"login: ").unwrap();
    console.write_all(b"login: ").unwrap();
    console.flush_outputs().unwrap();
    assert_eq!(uart_state.lock().unwrap().log, b"login: login: ");
    assert_eq!(framebuffer_state.lock().unwrap().log, b"login: login: ");
}

#[test]
fn backpressure_retains_bytes_until_the_sink_drains() {
    let mut console = Multiplexer::new();
    let (output, state) = MockOutput::new(2);
    console.add_output(output);

    assert_eq!(console.write_all(b"abcdef"), Ok(6));
    // The synchronous drain takes what the sink accepts; the rest stays queued.
    assert_eq!(state.lock().unwrap().log, b"ab");
    assert_eq!(console.pending_len(), 4);
    let _ = console.flush_outputs();
    assert_eq!(state.lock().unwrap().log, b"ab");
    state.lock().unwrap().capacity = 16;
    console.flush_outputs().unwrap();
    assert_eq!(state.lock().unwrap().log, b"abcdef");
}

#[test]
fn budgeted_flush_drains_short_bursts() {
    let mut console = Multiplexer::new();
    let (output, state) = MockOutput::new(3);
    console.add_output(output);

    assert_eq!(console.write_all(b"abcdef"), Ok(6));
    // The synchronous drain wrote what the sink accepted; the flusher takes the leftovers.
    assert_eq!(state.lock().unwrap().log, b"abc");
    assert_eq!(console.pending_len(), 3);
    state.lock().unwrap().capacity = 16;
    assert_eq!(console.flush_outputs_budget(2), Ok(true));
    assert_eq!(state.lock().unwrap().log, b"abcde");
    assert_eq!(console.pending_len(), 1);
    assert_eq!(console.flush_outputs_budget(16), Ok(false));
    assert_eq!(state.lock().unwrap().log, b"abcdef");
    assert_eq!(console.pending_len(), 0);
}

/// The asynchronous flusher budget (`FLUSH_BUDGET` in `main.rs`).
const FLUSH_BUDGET: usize = 64;

/// The exact 76-byte brush redraw frame the interactive shell wrote in the preserved S871 KVM
/// capture `tickets/evidence/artifacts/S871-QTEST-REDRAW/kvm4-run-12-raw-serial.bin`
/// (sha256 `09abab78ed40917dcb8436360b5890ae4457f54b34951f969c9144a8e7c7a7d1`), byte offset
/// 12105. It is one shell `WRITE` and larger than the flusher budget.
const S871_REDRAW_FRAME: &[u8] = b"\r\x1b[J\x1b[38;5;183mraven# \x1b[0m\x1b[1;32m/bin/uname\x1b[0m\x1b[90m \x1b[0m\x1b[3;39m-a\x1b[0m\r\x1b[20C";

/// The kernel's own console line, byte-identical to the `kprintln!("init exited ({code})")` in
/// `kernel/src/process/mod.rs` when pid 1 exits.
const KERNEL_INIT_EXITED: &[u8] = b"init exited (0)\r\n";

#[test]
fn kernel_line_never_splits_one_console_write() {
    let mut console = Multiplexer::new();
    let (output, state) = MockOutput::new(4096);
    console.add_output(output);

    // One shell prompt redraw write, then the asynchronous flusher pass with the production
    // budget, then the kernel's own line written directly to the same UART.
    assert_eq!(
        console.write_all(S871_REDRAW_FRAME),
        Ok(S871_REDRAW_FRAME.len())
    );
    let _ = console.flush_outputs_budget(FLUSH_BUDGET);
    state
        .lock()
        .unwrap()
        .log
        .extend_from_slice(KERNEL_INIT_EXITED);
    console.flush_outputs().unwrap();

    let state = state.lock().unwrap();
    assert_eq!(
        state.log,
        [S871_REDRAW_FRAME, KERNEL_INIT_EXITED].concat(),
        "the kernel line split the console write"
    );
    assert_eq!(
        state.writes, 1,
        "one console write must reach the sink under one lock hold"
    );
}

#[test]
fn a_lost_output_is_retired_and_the_other_sink_stays_live() {
    let mut console = Multiplexer::new();
    let (lost, lost_state) = MockOutput::new(64);
    let (live, live_state) = MockOutput::new(64);
    console.add_output(lost);
    console.add_output(live);
    lost_state.lock().unwrap().closed = true;

    console.write_all(b"x").unwrap();
    let _ = console.flush_outputs();
    assert_eq!(live_state.lock().unwrap().log, b"x");
    assert_eq!(console.output_count(), 1);
}

#[test]
fn a_lost_input_is_retired_and_eof_only_when_all_inputs_end() {
    let mut console = Multiplexer::new();
    let (uart, uart_state) = MockInput::new(b"");
    let (keyboard, keyboard_state) = MockInput::new(b"k\n");
    console.add_input(uart);
    console.add_input(keyboard);

    uart_state.lock().unwrap().closed = true;
    assert_eq!(console.pump(), 2);
    assert_eq!(take(&mut console, 8), b"k\n");
    assert!(!console.eof());
    assert_eq!(console.input_count(), 1);

    keyboard_state.lock().unwrap().closed = true;
    console.pump();
    assert!(console.eof());
}

#[test]
fn interrupt_and_flush_are_visible_to_the_scheme_reader() {
    let mut console = Multiplexer::new();
    console.feed(b"ab\x03");
    assert!(console.take_interrupt());
    assert!(!console.take_interrupt());
    console.feed(b"line");
    assert!(console.flush() >= 4);
    assert_eq!(take(&mut console, 8), b"");
}

#[test]
fn flush_clears_a_latched_interrupt() {
    let mut console = Multiplexer::new();
    console.feed(b"ab\x03");
    assert_eq!(console.flush(), 0);
    assert!(!console.take_interrupt());
    // A fresh read after the handoff stays idle instead of returning the old `-EINTR`.
    assert_eq!(take(&mut console, 8), b"");
    console.feed(b"root\n");
    assert_eq!(take(&mut console, 8), b"root\n");
}

#[test]
fn kbd_console_bytes_reach_the_console_reader() {
    // The `kbd:console` reader thread uses this same path: a scheme/mock source feeds the
    // multiplexer and the canonical line is what `tty:console` readers receive.
    let mut console = Multiplexer::new();
    let (keyboard, _keyboard_state) = MockInput::new(b"root\n");
    console.add_input(keyboard);
    let (output, state) = MockOutput::new(64);
    console.add_output(output);

    assert_eq!(console.pump(), 5);
    console.flush_outputs().unwrap();
    assert_eq!(take(&mut console, 8), b"root\n");
    assert_eq!(state.lock().unwrap().log, b"root\r\n");
}

#[test]
fn output_plan_prefers_the_provider_and_never_duplicates_uart() {
    let with_provider = initial_output_plan(true);
    assert!(with_provider.framebuffer);
    assert!(!with_provider.uart);

    let without_provider = initial_output_plan(false);
    assert!(!without_provider.framebuffer);
    assert!(without_provider.uart);
}

#[test]
fn uart_fallback_is_attached_only_after_the_last_provider_sink_is_lost() {
    assert!(attach_uart_fallback(0, false));
    assert!(!attach_uart_fallback(1, false));
    assert!(!attach_uart_fallback(0, true));
    assert!(!attach_uart_fallback(2, true));
}
