// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn uart_tx_full_fifo_yields() {
    let mut reads = 0;
    let sent = send(b'A', |byte| {
        assert_eq!(byte, b'A');
        reads += 1;
        reads > 1
    });
    assert_eq!(reads, 1, "must return on the first full FIFO indication");
    assert!(!sent);
}

#[test]
fn uart_tx_ready() {
    assert!(send(b'B', |byte| byte == b'B'));
}

#[test]
fn split_crlf_survives_backpressure_and_wraparound() {
    let mut tx = Transmitter::<4>::new();
    assert!(tx.enqueue(b"a\nbc"));
    assert_eq!(tx.service(16, |_| false), 0);
    assert_eq!(tx.pending(), 4);
    let mut wire = [0; 6];
    let mut count = 0;
    let mut put = |b| {
        wire[count] = b;
        count += 1;
        true
    };
    assert_eq!(tx.service(2, &mut put), 2);
    assert!(!tx.enqueue(b"xx"));
    assert!(tx.enqueue(b"d"));
    assert_eq!(tx.service(16, |_| false), 0);
    assert_eq!(tx.service(16, put), 4);
    assert_eq!(wire, *b"a\r\nbcd");
    assert_eq!(tx.pending(), 0);
    assert_eq!(tx.service(16, |_| panic!("idle TX")), 0);
}

#[test]
fn maximum_write_all_newlines_and_restart() {
    let mut tx = Transmitter::<4096>::new();
    for _ in 0..2 {
        assert!(tx.enqueue(&[b'\n'; 4096]));
        assert!(!tx.enqueue(b"x"));
        let mut n = 0;
        while tx.pending() != 0 {
            let progress = tx.service(15, |b| {
                assert_eq!(b, b"\r\n"[n % 2]);
                n += 1;
                true
            });
            assert!((1..=15).contains(&progress));
        }
        assert_eq!(n, 8192);
    }
}
