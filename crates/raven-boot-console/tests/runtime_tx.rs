// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Replay interleaved writes against a throttled UART. A failed admission
//! must leave both the stream and the sender's position unchanged.

use raven_boot_console::tx::Transmitter;

#[test]
fn concurrent_writers_preserve_admission_order_through_restart() {
    use std::sync::{Barrier, Mutex};

    // The kernel serializes the two sinks at admission and serializes
    // service/disarm with enqueue. The FIFO can interrupt between writes.
    let sinks = Mutex::new((Transmitter::<64>::new(), Vec::new()));
    let barrier = Barrier::new(3);
    let mut wire = Vec::new();
    for round in 0..4 {
        let sinks = &sinks;
        let barrier = &barrier;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        std::thread::scope(|scope| {
            for source in ["diagnostic", "raw"] {
                scope.spawn(move || {
                    barrier.wait();
                    for seq in 0..100 {
                        let record = format!("{source}:{round}:{seq}\n");
                        loop {
                            let mut sinks = sinks.lock().unwrap();
                            if sinks.0.enqueue(record.as_bytes()) {
                                sinks.1.extend_from_slice(record.as_bytes());
                                break;
                            }
                            drop(sinks);
                            assert!(std::time::Instant::now() < deadline);
                            std::thread::yield_now();
                        }
                    }
                });
            }
            barrier.wait();
            loop {
                let mut sinks = sinks.lock().unwrap();
                sinks.0.service(7, |byte| {
                    wire.push(byte);
                    true
                });
                if sinks.0.pending() == 0
                    && sinks.1.iter().filter(|&&b| b == b'\n').count() == (round + 1) * 200
                {
                    break;
                }
                drop(sinks);
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
        });
    }
    let (_, display) = sinks.into_inner().unwrap();
    let text = String::from_utf8(display).unwrap();
    assert_eq!(wire, text.replace('\n', "\r\n").as_bytes());
}

#[test]
fn saturated_console_preserves_both_streams() {
    let mut tx = Transmitter::<128>::new();
    let mut display = Vec::new();
    let mut wire = Vec::new();
    let mut rejected = 0;
    let mut next = 0;
    for tick in 0..10_000 {
        if next < 300 {
            let record = if next % 3 == 0 {
                format!("diagnostic {next}\n")
            } else {
                format!("\x1b[2K\rframe {next}\r\n")
            };
            if tx.enqueue(record.as_bytes()) {
                display.extend_from_slice(record.as_bytes());
                next += 1;
            } else {
                rejected += 1;
                let before = tx.pending();
                // A cancelled writer never commits even a prefix.
                assert!(!tx.enqueue(&[b'!'; 128]));
                assert_eq!(tx.pending(), before);
            }
        }
        // Include full FIFO, partial fills, a sustained stall and restart.
        let mut room = if (100..500).contains(&tick) {
            0
        } else {
            tick % 9
        };
        tx.service(16, |b| {
            if room == 0 {
                return false;
            }
            room -= 1;
            wire.push(b);
            true
        });
        if next == 300 && tx.pending() == 0 {
            break;
        }
    }
    assert_eq!(next, 300);
    assert!(rejected > 400);
    assert_eq!(tx.pending(), 0);
    let text = String::from_utf8(display).unwrap();
    assert_eq!(wire, text.replace('\n', "\r\n").as_bytes());
    assert_eq!(tx.service(16, |_| panic!("idle FIFO access")), 0);
}
