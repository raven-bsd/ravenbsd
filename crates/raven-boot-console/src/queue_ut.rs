// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

extern crate std;

use super::queue::{BootQueue, Kind, Phase, QueueError, Sink};
use raven_cmdline::LogLevel;
use std::vec::Vec;

const INFO: Kind = Kind::Diagnostic(LogLevel::Info);

fn take<const N: usize>(queue: &mut BootQueue<N>, sink: Sink) -> (Kind, u64, Vec<u8>) {
    let mut bytes = [0; 4096];
    let record = queue.pop(sink, &mut bytes).unwrap();
    (record.kind, record.ms, bytes[..record.len].to_vec())
}

#[test]
fn producers_only_append_and_each_sink_consumes_independently() {
    let mut queue = BootQueue::<128>::new();
    let warning = Kind::Diagnostic(LogLevel::Warn);
    let wake = queue.push(warning, 123, b"kernel: link down").unwrap();
    assert!(wake.display && wake.uart);
    let wake = queue.push(Kind::Raw, 124, b"raw\x1b[31m").unwrap();
    assert!(!wake.display && !wake.uart);
    assert_eq!(
        take(&mut queue, Sink::Display),
        (warning, 123, b"kernel: link down".to_vec())
    );
    assert_eq!(
        take(&mut queue, Sink::Display),
        (Kind::Raw, 124, b"raw\x1b[31m".to_vec())
    );
    assert!(!queue.pending(Sink::Display));
    assert!(queue.pending(Sink::Uart));
    assert_eq!(
        take(&mut queue, Sink::Uart),
        (warning, 123, b"kernel: link down".to_vec())
    );
    assert_eq!(take(&mut queue, Sink::Uart).2, b"raw\x1b[31m");
}

#[test]
fn handoff_requires_both_sinks_to_finish_after_the_last_record() {
    let mut queue = BootQueue::<128>::new();
    queue.push(INFO, 1, b"last boot event").unwrap();
    assert!(!queue.complete(Sink::Display));
    assert!(queue.close());
    assert!(!queue.close());
    assert_eq!(queue.phase(), Phase::Draining);
    assert!(!queue.complete(Sink::Display));
    assert_eq!(
        queue.push(Kind::Raw, 2, b"Welcome"),
        Err(QueueError::Closed)
    );
    assert_eq!(queue.push(INFO, 2, b"late"), Err(QueueError::Closed));
    take(&mut queue, Sink::Display);
    assert!(queue.complete(Sink::Display));
    assert_eq!(queue.phase(), Phase::Draining);
    take(&mut queue, Sink::Uart);
    assert!(queue.complete(Sink::Uart));
    assert_eq!(queue.phase(), Phase::Synchronous);
    assert!(queue.pop(Sink::Display, &mut [0; 128]).is_none());
    assert_eq!(
        queue.push(Kind::Raw, 3, b"Welcome"),
        Err(QueueError::Closed)
    );
}

#[test]
fn overload_drops_whole_diagnostics_without_overwriting_raw_or_partial_escapes() {
    let mut queue = BootQueue::<48>::new();
    queue.push(Kind::Raw, 1, b"\x1b[31mimportant").unwrap();
    assert_eq!(queue.push(INFO, 2, &[b'x'; 40]), Err(QueueError::Full));
    assert_eq!(queue.dropped(), 1);
    assert_eq!(queue.push(Kind::Raw, 3, &[b'x'; 40]), Err(QueueError::Full));
    assert_eq!(queue.dropped(), 1);
    assert_eq!(take(&mut queue, Sink::Display).2, b"\x1b[31mimportant");
    assert_eq!(take(&mut queue, Sink::Uart).2, b"\x1b[31mimportant");
    assert!(queue.push(Kind::Raw, 4, b"retry").is_ok());
}

#[test]
fn wrapped_records_preserve_exact_bytes_for_both_sinks() {
    let mut queue = BootQueue::<64>::new();
    for ms in 0..1000 {
        let body = [ms as u8; 17];
        queue.push(Kind::Raw, ms, &body).unwrap();
        let mut too_small = [0; 16];
        assert!(queue.pop(Sink::Display, &mut too_small).is_none());
        for sink in [Sink::Uart, Sink::Display] {
            assert_eq!(take(&mut queue, sink), (Kind::Raw, ms, body.to_vec()));
        }
    }
}

#[test]
fn tiny_and_oversized_queues_reject_without_panicking() {
    let mut queue = BootQueue::<0>::new();
    assert_eq!(queue.push(Kind::Raw, 0, b"x"), Err(QueueError::Full));
    let mut queue = BootQueue::<32>::new();
    assert_eq!(
        queue.push(Kind::Raw, 0, &[0; 65536]),
        Err(QueueError::TooLarge)
    );
    let mut queue = BootQueue::<8192>::new();
    assert_eq!(queue.push(INFO, 0, &[0; 4097]), Err(QueueError::TooLarge));
}
