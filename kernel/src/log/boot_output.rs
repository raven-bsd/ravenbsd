// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pi boot-only deferred console ownership.
//!
//! FreeBSD sys/dev/vt/vt_core.c (`vtterm_done`, `vt_timer`, `vt_flush`) separates terminal
//! updates from a coalesced repaint and returns to a direct flush for the synchronous console.
//! Raven additionally queues the unparsed records and gives UART its own consumer. The HDMI
//! worker owns both parsing and painting: its off-screen image is stable during presentation,
//! without another framebuffer-sized snapshot. Unlike VT's timer callback, all work runs in
//! schedulable thread context. No hardware operation is performed under the transport lock.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use raven_abi::errno::Errno;
use raven_boot_console::queue::{BootQueue, Kind, MAX_PAYLOAD, Phase, QueueError, Sink, Wake};
use raven_boot_console::{Console, DEFAULT_COLUMNS};

use crate::arch::aarch64::{fb, serial};
use crate::sched::{self, wait::WaitQueue};
use crate::sync::IrqSpinLock;

const CAPACITY: usize = 128 * 1024;
const MAX_RAW: usize = MAX_PAYLOAD;
const RECORDS_PER_FRAME: usize = 32;
// FreeBSD VT_TIMERFREQ: 25 Hz. No timer or periodic wakeup is armed while idle.
const FRAME_NS: u64 = 40_000_000;
const STATE_KEY: u64 = 2;

struct State {
    queue: BootQueue<CAPACITY>,
    closing: bool,
    // Raw writers admitted before the fence must finish enqueueing before it can close.
    raw_writers: usize,
}

static OUTPUT: IrqSpinLock<State> = IrqSpinLock::new(State {
    queue: BootQueue::new(),
    closing: false,
    raw_writers: 0,
});
static WAIT: WaitQueue = WaitQueue::new();
static CONFIG: AtomicU8 = AtomicU8::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);

pub fn configure(debug: bool, ascii: bool) {
    CONFIG.store(u8::from(debug) | (u8::from(ascii) << 1), Ordering::Release);
}

/// Called once after the scheduler and timer are usable, before starting init.
pub fn start() -> Result<(), Errno> {
    STARTED.store(true, Ordering::Release);
    sched::spawn_kernel("boot-hdmi", display_worker)?;
    sched::spawn_kernel("boot-uart", uart_worker)?;
    Ok(())
}

/// Fatal pre-scheduler boot errors must remain visible even though no consumer can run yet.
/// Once workers exist, panic/exception output keeps its existing direct UART fallback instead.
pub fn flush_early() {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    {
        let mut state = OUTPUT.lock();
        state.closing = true;
        state.queue.close();
    }
    worker(Sink::Display, true);
    worker(Sink::Uart, true);
}

fn notify(wake: Wake) {
    if wake.display {
        WAIT.wake(0, Sink::Display as u64, 1);
    }
    if wake.uart {
        WAIT.wake(0, Sink::Uart as u64, 1);
    }
}

/// True means handled here (including counted overload), false means synchronous ownership.
pub fn diagnostic(ms: u64, level: crate::cmdline::LogLevel, body: &[u8]) -> bool {
    let result = {
        let mut state = OUTPUT.lock();
        if state.queue.phase() == Phase::Synchronous {
            // Both separators are already visible. Keep ordinary diagnostics in klog,
            // including allocations during framebuffer handoff before PRESENTATION closes.
            // Only the explicit debug destination may resume synchronous diagnostics.
            return CONFIG.load(Ordering::Acquire) & 1 == 0;
        }
        if state.closing {
            // Retained by the caller in klog, not admitted behind the closing separator.
            return true;
        }
        state.queue.push(Kind::Diagnostic(level), ms, body)
    };
    if let Ok(wake) = result {
        notify(wake);
    }
    true
}

/// Preserve raw terminal bytes, with backpressure only when the bounded FIFO is exhausted.
/// A pre-fence writer owns an admission until all its chunks are queued; finish waits for it.
pub fn raw(bytes: &[u8]) -> Result<bool, Errno> {
    loop {
        let mut state = OUTPUT.lock();
        if state.queue.phase() == Phase::Synchronous {
            return Ok(false);
        }
        if !state.closing {
            state.raw_writers = state
                .raw_writers
                .checked_add(1)
                .unwrap_or_else(|| panic!("boot console: raw writer count overflow"));
            break;
        }
        drop(state);
        wait(STATE_KEY, || {
            OUTPUT.lock().queue.phase() != Phase::Synchronous
        })?;
    }
    let _admission = RawAdmission;
    for chunk in bytes.chunks(MAX_RAW) {
        loop {
            let result = OUTPUT.lock().queue.push(Kind::Raw, 0, chunk);
            match result {
                Ok(wake) => {
                    notify(wake);
                    break;
                }
                Err(QueueError::Full) => {
                    wait(STATE_KEY, || !OUTPUT.lock().queue.room(chunk.len()))?;
                }
                // Admission cannot close while this writer owns its reservation.
                Err(_) => panic!("boot console: invalid raw admission"),
            }
        }
    }
    Ok(true)
}

struct RawAdmission;

impl Drop for RawAdmission {
    fn drop(&mut self) {
        let closed = {
            let mut state = OUTPUT.lock();
            state.raw_writers = state
                .raw_writers
                .checked_sub(1)
                .unwrap_or_else(|| panic!("boot console: raw writer count underflow"));
            if state.closing && state.raw_writers == 0 {
                state.queue.close()
            } else {
                false
            }
        };
        WAIT.wake(0, STATE_KEY, usize::MAX);
        if closed {
            notify(Wake {
                display: true,
                uart: true,
            });
        }
    }
}

/// Close admission, drain both sinks, then relinquish hardware before Welcome may be written.
pub fn finish() -> Result<(), Errno> {
    {
        let mut state = OUTPUT.lock();
        state.closing = true;
        if state.raw_writers == 0 {
            state.queue.close();
        }
    }
    notify(Wake {
        display: true,
        uart: true,
    });
    while OUTPUT.lock().queue.phase() != Phase::Synchronous {
        wait(STATE_KEY, || {
            OUTPUT.lock().queue.phase() != Phase::Synchronous
        })?;
    }
    Ok(())
}

fn wait(key: u64, condition: impl FnOnce() -> bool) -> Result<(), Errno> {
    // Same begin/enqueue/recheck/block protocol as the pipe and futex paths. The queue lock
    // is never held across enqueue or wake, so producer/wait-queue lock order cannot invert.
    let id = sched::current_thread().ok_or(Errno::ESRCH)?.id;
    let token = sched::begin_block()?;
    let result = match WAIT.enqueue_if(0, key, || Ok(condition())) {
        Ok(true) => {
            let status = sched::block_current();
            WAIT.remove(0, key, id);
            if status == 0 {
                Ok(())
            } else {
                Err(Errno::EINTR)
            }
        }
        Ok(false) => Ok(()),
        Err(error) => Err(error),
    };
    sched::end_block(token);
    result
}

fn display_worker() {
    worker(Sink::Display, false);
}

fn uart_worker() {
    worker(Sink::Uart, false);
}

fn worker(sink: Sink, early: bool) {
    let config = CONFIG.load(Ordering::Acquire);
    let mut console = match sink {
        Sink::Display => {
            Console::with_columns(fb::columns().map_or(DEFAULT_COLUMNS, |columns| columns as usize))
        }
        Sink::Uart => Console::serial(),
    };
    console.debug = config & 1 != 0;
    console.ascii = config & 2 != 0;
    let mut body = [0; MAX_RAW];
    let mut out = BufferedSink::new(sink, early);
    loop {
        if sink == Sink::Display {
            fb::begin_batch();
        }
        let mut processed = false;
        for _ in 0..RECORDS_PER_FRAME {
            let record = OUTPUT.lock().queue.pop(sink, &mut body);
            let Some(record) = record else { break };
            WAIT.wake(0, STATE_KEY, usize::MAX);
            let bytes = body
                .get(..record.len)
                .unwrap_or_else(|| panic!("boot console: invalid record length"));
            match record.kind {
                Kind::Diagnostic(level) => {
                    let _ = console.diagnostic_at(&mut out, record.ms, level, bytes);
                }
                Kind::Raw => out.bytes(bytes),
            }
            processed = true;
        }
        let closing = {
            let state = OUTPUT.lock();
            state.queue.phase() == Phase::Draining && !state.queue.pending(sink)
        };
        if closing {
            let dropped = OUTPUT.lock().queue.dropped();
            if dropped != 0 {
                let _ = write!(
                    out,
                    "boot console: {dropped} diagnostics omitted; see klog\r\n"
                );
            }
            let _ = console.finish(&mut out);
        }
        out.flush();
        if sink == Sink::Display {
            fb::end_batch();
        }
        if closing {
            if sink == Sink::Uart && !serial::drain_tx() {
                panic!("boot console: UART drain timed out");
            }
            OUTPUT.lock().queue.complete(sink);
            WAIT.wake(0, STATE_KEY, usize::MAX);
            return; // No hardware access is possible after the acknowledgement.
        }
        if early {
            continue; // Fatal early flush never enters the scheduler or waits for interrupts.
        }
        if processed {
            if sink == Sink::Display && OUTPUT.lock().queue.phase() == Phase::Boot {
                let _ = sched::sleep::sleep_ns(FRAME_NS);
            } else {
                sched::yield_now();
            }
        }
        wait(sink as u64, || {
            let state = OUTPUT.lock();
            state.queue.phase() == Phase::Boot && !state.queue.pending(sink)
        })
        .unwrap_or_else(|_| panic!("boot console: worker wait cancelled"));
    }
}

/// Amortize the boot formatter's individual character writes before feeding the parser/UART.
struct BufferedSink {
    sink: Sink,
    early: bool,
    bytes: [u8; 512],
    len: usize,
}

impl BufferedSink {
    fn new(sink: Sink, early: bool) -> Self {
        Self {
            sink,
            early,
            bytes: [0; 512],
            len: 0,
        }
    }

    fn bytes(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let remaining = self
                .bytes
                .get_mut(self.len..)
                .unwrap_or_else(|| panic!("boot console: invalid buffer cursor"));
            let n = bytes.len().min(remaining.len());
            let (head, tail) = bytes.split_at(n);
            remaining
                .get_mut(..n)
                .unwrap_or_else(|| panic!("boot console: invalid buffer length"))
                .copy_from_slice(head);
            self.len = self.len.saturating_add(n);
            bytes = tail;
            if self.len == self.bytes.len() {
                self.flush();
            }
        }
    }

    fn flush(&mut self) {
        if self.len == 0 {
            return;
        }
        let bytes = self
            .bytes
            .get(..self.len)
            .unwrap_or_else(|| panic!("boot console: invalid flush length"));
        match self.sink {
            Sink::Display => fb::write_text(bytes),
            Sink::Uart if self.early => serial::write_uart_bytes(bytes),
            Sink::Uart => {
                for byte in bytes {
                    if *byte == b'\n' {
                        boot_uart_byte(b'\r');
                    }
                    boot_uart_byte(*byte);
                }
            }
        }
        self.len = 0;
    }
}

fn boot_uart_byte(byte: u8) {
    // Kernel workers are cooperative. Polling a whole line at 115200 baud would still occupy
    // the boot CPU even outside a lock. Let other threads run while the FIFO transmits.
    for _ in 0..100 {
        if serial::try_write_byte(byte) {
            return;
        }
        let _ = sched::sleep::sleep_ns(1_000_000);
    }
    panic!("boot console: UART FIFO remained full");
}

impl Write for BufferedSink {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.bytes(text.as_bytes());
        Ok(())
    }
}
