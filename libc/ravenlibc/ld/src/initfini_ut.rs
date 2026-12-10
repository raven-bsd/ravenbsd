// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// A non-reentrant spin lock with the same shape as the target `LOADER_LOCK`.
struct TestLock(AtomicBool);

impl CallbackLock for TestLock {
    fn acquire(&self) {
        while self
            .0
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
    }

    fn release(&self) {
        self.0.store(false, Ordering::Release);
    }
}

#[test]
fn a_callback_can_reenter_the_loader_lock() {
    // The caller holds the lock, exactly as the loader does before it invokes a constructor,
    // destructor or PHDR callback.
    let lock = Arc::new(TestLock(AtomicBool::new(true)));
    let callback_lock = Arc::clone(&lock);
    let (sender, receiver) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let value = call_without_lock(lock.as_ref(), || {
            // The application callback calls another serialised loader API on this thread.
            callback_lock.acquire();
            callback_lock.release();
            7
        });
        let _ = sender.send(value);
    });
    match receiver.recv_timeout(Duration::from_secs(2)) {
        Ok(value) => assert_eq!(value, 7),
        Err(_) => panic!("callback deadlocked on the loader lock"),
    }
    worker.join().expect("callback thread");
}

#[test]
fn the_lock_is_reacquired_after_the_callback() {
    let lock = TestLock(AtomicBool::new(true));
    let value = call_without_lock(&lock, || 11);
    assert_eq!(value, 11);
    assert!(lock.0.load(Ordering::Acquire), "lock must be held again");
}
