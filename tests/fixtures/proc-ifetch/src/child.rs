// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S863 child: the `rsh -c` thread shape.
//!
//! The main thread blocks in `FUTEX_WAIT`; the session thread sets the word,
//! calls `FUTEX_WAKE` and returns (`THREAD_EXIT`). The woken main thread returns
//! from `main`, which makes the runtime call `exit(0)` and tears the process
//! down. The fault under test is the session thread's return to user mode after
//! that teardown: its post-`FUTEX_WAKE` instruction must never execute.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![allow(unsafe_code)] // The thread argument carries a static reference; SAFETY below.

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use core::sync::atomic::{AtomicU32, Ordering};

    use raven_rt::entry;

    /// Session-thread stack; the rsh session thread uses `raven_rt::thread::spawn`.
    const SESSION_STACK: usize = 16 * 1024;
    /// One tick is enough for the main thread to reach `FUTEX_WAIT`.
    const READY_DELAY_NS: u64 = 1_000_000;

    static GO: AtomicU32 = AtomicU32::new(0);
    static DONE: AtomicU32 = AtomicU32::new(0);

    entry!(main);

    fn main(_args: raven_rt::Args) -> i32 {
        let _ = raven_rt::thread::spawn(session, &DONE as *const AtomicU32 as usize, SESSION_STACK);
        // Tell the session thread the waiter is about to block, then block. The
        // short session-side delay makes the main thread reach `FUTEX_WAIT`
        // first, so the wake enqueues it on the waker's CPU and sets
        // `need_resched` exactly as `rsh -c` does.
        GO.store(1, Ordering::Release);
        while DONE.load(Ordering::Acquire) == 0 {
            let _ = raven_rt::futex_wait(&DONE, 0, None);
        }
        0
    }

    fn session(argument: usize) {
        // SAFETY: `main` passes `&DONE`, a static that outlives this thread.
        let done = unsafe { &*(argument as *const AtomicU32) };
        while GO.load(Ordering::Acquire) == 0 {
            core::hint::spin_loop();
        }
        let _ = raven_rt::nanosleep(READY_DELAY_NS);
        done.store(1, Ordering::Release);
        let _ = raven_rt::futex_wake(done, u32::MAX);
        // Returning runs THREAD_EXIT. The bug is the syscall return above
        // continuing into user mode after the process address space was freed.
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
