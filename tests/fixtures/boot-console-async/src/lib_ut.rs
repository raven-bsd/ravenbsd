// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::{
    arch::aarch64::{fb, serial},
    boot_output, sched,
};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < deadline, "worker did not make progress");
        std::thread::yield_now();
    }
}

fn join_workers() {
    for worker in sched::WORKERS.lock().unwrap().drain(..) {
        worker.join().unwrap();
    }
}

fn diagnostic(ms: u64, body: &[u8]) -> bool {
    boot_output::diagnostic(ms, raven_cmdline::LogLevel::Info, body)
}

#[test]
fn post_separator_allocation_and_concurrent_diagnostics_stay_retained() {
    boot_output::configure(false, true);
    boot_output::start().unwrap();
    boot_output::finish().unwrap();
    join_workers();
    let before = serial::UART.lock().unwrap().clone();
    // fb::start_deferred allocates after queue completion, before log::finish_boot
    // closes its synchronous Console. A false result would present this diagnostic.
    assert!(diagnostic(7940, b"heap-grow: mapped=8388608"));
    let producers: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                for _ in 0..100 {
                    assert!(diagnostic(8000, b"driver: late diagnostic"));
                }
            })
        })
        .collect();
    for producer in producers {
        producer.join().unwrap();
    }
    assert_eq!(*serial::UART.lock().unwrap(), before);
    assert!(!boot_output::raw(b"Welcome\nlogin: ").unwrap());
}

#[test]
fn actual_consumers_are_independent_and_welcome_is_synchronous_after_the_fence() {
    boot_output::configure(false, true);
    *serial::STALL.0.lock().unwrap() = true;
    for i in 0..100 {
        assert!(diagnostic(i, b"boot: ready"));
    }
    // Nothing was parsed, painted or transmitted by the producers, even before scheduling.
    assert!(fb::display().lock().unwrap().stream.is_empty());
    assert!(serial::UART.lock().unwrap().is_empty());
    boot_output::start().unwrap();
    until(|| serial::ENTERED.load(Ordering::SeqCst));
    until(|| {
        fb::display()
            .lock()
            .unwrap()
            .stream
            .windows(5)
            .any(|s| s == b"ready")
    });

    // UART is blocked inside its hardware sink. Producers and the HDMI worker still run.
    let (produced, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for i in 100..200 {
            assert!(diagnostic(i, b"boot: ready"));
        }
        produced.send(()).unwrap();
    });
    receive.recv_timeout(Duration::from_secs(1)).unwrap();

    let (finished, receive) = mpsc::channel();
    let fence = std::thread::spawn(move || {
        boot_output::finish().unwrap();
        finished.send(()).unwrap();
    });
    until(|| sched::STATE_WAITERS.load(Ordering::SeqCst) != 0);
    assert!(receive.try_recv().is_err(), "handoff overtook blocked UART");
    *serial::STALL.0.lock().unwrap() = false;
    serial::STALL.1.notify_all();
    receive.recv_timeout(Duration::from_secs(3)).unwrap();
    fence.join().unwrap();
    join_workers();
    assert!(serial::DRAINED.load(Ordering::SeqCst));

    let mut expected = String::new();
    let mut console = raven_boot_console::Console::new();
    console.ascii = true;
    for i in 0..200 {
        console
            .diagnostic(&mut expected, i, b"boot: ready")
            .unwrap();
    }
    console.finish(&mut expected).unwrap();
    let display = fb::display().lock().unwrap();
    assert_eq!(display.stream, expected.as_bytes());
    assert!(
        display.frames < 20,
        "repainted each message instead of coalescing"
    );
    let mut reference_pixels = vec![0; 864 * 480 * 4];
    let mut screen = fb::screen(&mut reference_pixels);
    let mut text = raven_fb::TextConsole::new(&screen).unwrap();
    text.clear(&mut screen).unwrap();
    text.write(&mut screen, expected.as_bytes()).unwrap();
    assert_eq!(
        display.pixels, reference_pixels,
        "batched parser changed the final screen"
    );
    let frames = display.frames;
    drop(display);
    assert_eq!(
        *serial::UART.lock().unwrap(),
        expected.replace('\n', "\r\n").as_bytes()
    );

    // The production route now refuses asynchronous admission. The unchanged synchronous
    // caller owns both sinks and completes the Welcome write before returning.
    let welcome = b"\nWelcome to RavenBSD\nlogin: ";
    assert!(!boot_output::raw(welcome).unwrap());
    fb::write_text(welcome);
    serial::write_uart_bytes(welcome);
    assert!(fb::display().lock().unwrap().stream.ends_with(welcome));
    assert_eq!(fb::display().lock().unwrap().frames, frames + 1);
    boot_output::finish().unwrap(); // Idempotent; no live worker remains.
    assert!(diagnostic(999, b"after handoff"));
    assert!(!boot_output::raw(b"interactive edit").unwrap());
}

#[test]
fn explicit_debug_destination_keeps_synchronous_diagnostics() {
    boot_output::configure(true, true);
    boot_output::start().unwrap();
    boot_output::finish().unwrap();
    join_workers();
    assert!(!diagnostic(999, b"debug: after handoff"));
    assert!(!boot_output::raw(b"interactive").unwrap());
}

#[test]
fn full_raw_writer_admitted_before_close_is_drained_before_welcome() {
    boot_output::configure(false, true);
    // Escape sequences cross 4096-byte record and 512-byte formatter boundaries.
    let raw = b"\x1b[0m".repeat(40 * 1024);
    let expected = raw.clone();
    let writer = std::thread::spawn(move || assert!(boot_output::raw(&raw).unwrap()));
    until(|| sched::STATE_WAITERS.load(Ordering::SeqCst) != 0);
    let fence = std::thread::spawn(boot_output::finish);
    until(|| sched::STATE_WAITERS.load(Ordering::SeqCst) >= 2);
    boot_output::start().unwrap();
    writer.join().unwrap();
    fence.join().unwrap().unwrap();
    join_workers();
    let mut expected = expected;
    let mut console = raven_boot_console::Console::new();
    console.ascii = true;
    let mut separator = String::new();
    console.finish(&mut separator).unwrap();
    expected.extend_from_slice(separator.as_bytes());
    assert_eq!(fb::display().lock().unwrap().stream, expected);
    let expected = String::from_utf8(expected).unwrap().replace('\n', "\r\n");
    assert_eq!(*serial::UART.lock().unwrap(), expected.as_bytes());
    assert!(!boot_output::raw(b"Welcome").unwrap());
}

#[test]
fn early_fatal_boot_flush_needs_no_scheduler_and_preserves_the_error() {
    boot_output::configure(false, true);
    for _ in 0..65 {
        assert!(diagnostic(0, b"kernel: error: early boot failed"));
    }
    boot_output::flush_early();
    assert!(
        serial::UART
            .lock()
            .unwrap()
            .windows(17)
            .any(|s| s == b"early boot failed")
    );
    assert!(
        fb::display()
            .lock()
            .unwrap()
            .stream
            .ends_with(b"\x1b[0m\r\n")
    );
    assert_eq!(sched::BLOCKS.load(Ordering::SeqCst), 0);
    assert!(!boot_output::raw(b"direct recovery").unwrap());
}

#[test]
fn idle_workers_sleep_and_concurrent_handoffs_emit_one_separator() {
    boot_output::configure(false, true);
    boot_output::start().unwrap();
    until(|| sched::BLOCKS.load(Ordering::SeqCst) == 2);
    let frames = fb::display().lock().unwrap().frames;
    // Longer than a frame interval: idle workers must not wake to poll or repaint.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sched::BLOCKS.load(Ordering::SeqCst), 2);
    assert_eq!(fb::display().lock().unwrap().frames, frames);
    let a = std::thread::spawn(boot_output::finish);
    let b = std::thread::spawn(boot_output::finish);
    a.join().unwrap().unwrap();
    b.join().unwrap().unwrap();
    join_workers();
    let mut separator = String::new();
    let mut console = raven_boot_console::Console::new();
    console.ascii = true;
    console.finish(&mut separator).unwrap();
    assert_eq!(fb::display().lock().unwrap().stream, separator.as_bytes());
    assert_eq!(
        *serial::UART.lock().unwrap(),
        separator.replace('\n', "\r\n").as_bytes()
    );
}

#[test]
fn overloaded_diagnostics_are_accounted_without_partial_raw_writes() {
    boot_output::configure(false, true);
    let body = [b'x'; 1024];
    for _ in 0..160 {
        assert!(diagnostic(0, &body));
    }
    boot_output::start().unwrap();
    boot_output::finish().unwrap();
    join_workers();
    let output = fb::display().lock().unwrap();
    // Each admitted event needs 1035 transport bytes; exactly 126 fit in 128 KiB.
    let omitted = b"boot console: 34 diagnostics omitted; see klog\r\n";
    assert!(output.stream.windows(omitted.len()).any(|s| s == omitted));
    assert!(!boot_output::raw(b"Welcome").unwrap());
}

#[test]
fn failed_uart_is_bounded_and_cannot_silently_complete_handoff() {
    *serial::STALL.0.lock().unwrap() = true;
    diagnostic(0, b"boot: ready");
    boot_output::start().unwrap();
    // The second spawned worker is UART. Its bounded failure must not acknowledge the fence.
    let uart = sched::WORKERS.lock().unwrap().pop().unwrap();
    assert!(uart.join().is_err());
    assert!(!serial::DRAINED.load(Ordering::SeqCst));
}

#[test]
fn cancelled_raw_writer_releases_admission_and_does_not_poison_handoff() {
    boot_output::configure(false, true);
    let raw = b"\x1b[0m".repeat(1024);
    for _ in 0..31 {
        assert!(boot_output::raw(&raw).unwrap());
    }
    sched::cancel_next_wait();
    assert_eq!(
        boot_output::raw(&b"\x1b[1m".repeat(1024)),
        Err(raven_abi::errno::Errno::EINTR)
    );
    boot_output::start().unwrap();
    boot_output::finish().unwrap();
    join_workers();
    let mut expected = raw.repeat(31);
    let mut separator = String::new();
    let mut console = raven_boot_console::Console::new();
    console.ascii = true;
    console.finish(&mut separator).unwrap();
    expected.extend_from_slice(separator.as_bytes());
    assert_eq!(fb::display().lock().unwrap().stream, expected);
}

fn plain(text: &[u8]) -> String {
    let mut output = String::new();
    let mut escape = false;
    for ch in std::str::from_utf8(text).unwrap().chars() {
        if ch == '\x1b' {
            escape = true;
        } else if escape {
            if ch == 'm' {
                escape = false;
            }
        } else {
            output.push(ch);
        }
    }
    output
}

#[test]
fn actual_hdmi_consumer_uses_detected_columns_without_changing_uart_or_raw_bytes() {
    fb::COLUMNS.store(108, Ordering::Release);
    boot_output::configure(false, true);
    let body = format!("devd: {}", "x".repeat(100));
    assert!(diagnostic(1234, body.as_bytes()));
    assert!(boot_output::raw(b"raw:\x1b[31munchanged\x1b[0m\n").unwrap());
    boot_output::start().unwrap();
    boot_output::finish().unwrap();
    join_workers();
    let display = fb::display().lock().unwrap();
    let hdmi = plain(&display.stream);
    let uart = plain(&serial::UART.lock().unwrap()).replace('\r', "");
    let hdmi_lines: Vec<_> = hdmi.lines().collect();
    let uart_lines: Vec<_> = uart.lines().collect();
    assert_eq!(
        hdmi_lines[0].len(),
        108,
        "HDMI still wraps at UART's 80 columns"
    );
    assert_eq!(hdmi_lines[1].len(), 48);
    // Console::serial leaves visual wrapping to the attached terminal.
    assert_eq!(
        uart_lines[0],
        format!("001.23  {:18}  {}", "devd", "x".repeat(100))
    );
    assert_eq!(uart_lines[1], "raw:unchanged");
    assert_eq!(*hdmi_lines.last().unwrap(), "-".repeat(108));
    assert_eq!(*uart_lines.last().unwrap(), "-".repeat(80));
    let raw = b"raw:\x1b[31munchanged\x1b[0m\n";
    assert!(display.stream.windows(raw.len()).any(|part| part == raw));
    let uart_raw = b"raw:\x1b[31munchanged\x1b[0m\r\n";
    assert!(
        serial::UART
            .lock()
            .unwrap()
            .windows(uart_raw.len())
            .any(|part| part == uart_raw)
    );
}
