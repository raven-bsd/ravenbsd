// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Replay interleaved writes against a throttled UART. A failed admission
//! must leave both the stream and the sender's position unchanged.

use raven_boot_console::tx::Transmitter;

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
