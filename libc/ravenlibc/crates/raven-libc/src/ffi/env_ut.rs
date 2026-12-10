// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the shell stdio Env's thread seam.

use super::*;

/// R03: a contender on a stream word must park on the lock seam instead of spinning on the
/// owner word, and the release must wake it. The pre-fix `ShellEnv::wait` spin loop increments
/// [`WAIT_SPINS`] for the sampled window, which fails this row.
#[test]
fn stdio_wait_parks_instead_of_spinning() {
    let word: &'static AtomicI32 =
        std::boxed::Box::leak(std::boxed::Box::new(AtomicI32::new(0x1234)));
    WAIT_ENTRIES.store(0, Ordering::SeqCst);
    WAIT_SPINS.store(0, Ordering::SeqCst);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        ShellEnv.wait(word, 0x1234);
        let _ = done_tx.send(());
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while WAIT_ENTRIES.load(Ordering::Acquire) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "waiter never entered the lock wait"
        );
        std::thread::yield_now();
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    let spins_before_wake = WAIT_SPINS.load(Ordering::Acquire);
    word.store(0, Ordering::Release);
    ShellEnv.wake(word, 1);
    assert!(waiter.join().is_ok(), "waiter thread panicked");
    assert_eq!(
        spins_before_wake, 0,
        "contended stdio wait spun {spins_before_wake} times on the owner word instead of parking"
    );
    assert!(
        done_rx.try_recv().is_ok(),
        "wake did not release the waiter"
    );
}

#[test]
fn tid_fallback_is_nonzero() {
    assert_eq!(nonzero_tid(0), 1);
    assert_eq!(nonzero_tid(1), 1);
    assert_eq!(nonzero_tid(0x1234), 0x1234);
}

#[test]
fn threaded_uses_the_thread_state_gate() {
    assert_eq!(
        ShellEnv.threaded(),
        raven_libc_thread::sync::lock::threaded()
    );
}

#[test]
fn random_suffix_is_not_the_old_counter_lcg_sequence() {
    // These are the exact first two suffixes the removed counter/LCG produced.
    let old_first = b"op6rc1";
    let old_second = b"ro5m3c";
    let mut first = [0u8; 6];
    ShellEnv.random_suffix(&mut first);
    assert_ne!(&first, old_first);
    let mut second = [0u8; 6];
    ShellEnv.random_suffix(&mut second);
    assert_ne!(&second, old_second);
    assert_ne!(first, second);
}

#[test]
fn suffix_maps_uniform_draws_to_the_donor_alphabet() {
    let mut out = [0u8; 6];
    // 62 is the first accepted draw whose modulo is 0; uniform_with(62) rejects 0..3.
    let mut script = [62u32, 9, 10, 35, 36, 61].into_iter();
    suffix_with(&mut out, &mut || script.next().unwrap_or(61));
    assert_eq!(out, *b"09AZaz");
}

#[test]
fn suffix_rejects_draws_below_the_uniform_boundary() {
    let mut out = [0u8; 6];
    let mut calls = 0u32;
    let mut script = [0u32, 4].into_iter();
    suffix_with(&mut out, &mut || {
        calls += 1;
        script.next().unwrap_or(61)
    });
    // The first slot rejects 0 (below 2^32 % 62 == 4) and accepts 4.
    assert_eq!(calls, 7);
    assert_eq!(out, *b"4zzzzz");
}
