// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn worker_only_needs_one_wake_per_sleep() {
    let inbox = Inbox::new();
    assert!(!inbox.push(0), "worker has not started yet");
    assert_eq!(inbox.take(), Some(0));
    for _ in 0..100 {
        assert_eq!(inbox.take(), None);
        assert_eq!(inbox.waiting.load(Ordering::Acquire), 1);
        assert_eq!(inbox.take(), None); // spurious wake
        assert!(inbox.push(1));
        // Even a wake before futex_wait must invalidate its comparison.
        assert_eq!(inbox.waiting.load(Ordering::Acquire), 0);
        for i in 2..100 {
            assert!(!inbox.push(i));
        }
        for i in 1..100 {
            assert_eq!(inbox.take(), Some(i));
        }
        assert!(!inbox.push(100)); // still processing the last job
        assert_eq!(inbox.take(), Some(100));
    }
}

#[test]
fn concurrent_fifo_has_no_missed_parks() {
    let inbox = Inbox::new();
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            for expected in 0..50_000 {
                loop {
                    if let Some(i) = inbox.take() {
                        assert_eq!(i, expected);
                        break;
                    }
                    let start = std::time::Instant::now();
                    while inbox.waiting.load(Ordering::Acquire) == 1 {
                        std::thread::park_timeout(std::time::Duration::from_secs(2));
                        assert!(start.elapsed().as_secs() < 2, "missed wake");
                    }
                }
            }
        });
        for i in 0..50_000 {
            if inbox.push(i) {
                reader.thread().unpark();
            }
        }
    });
}
