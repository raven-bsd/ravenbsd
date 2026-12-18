// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! On-CPU time for signed tracing modules. Only the running thread's CPU updates
//! its clock; scheduler switches and trace pauses serialize with local IRQs masked.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::sched::{self, thread::Thread};
use crate::time;

pub(crate) struct ThreadRuntime {
    charged_ns: AtomicU64,
    // Zero denotes a stopped clock. The stored start time is biased by one.
    started: AtomicU64,
}

impl ThreadRuntime {
    pub(crate) const fn new() -> Self {
        Self {
            charged_ns: AtomicU64::new(0),
            started: AtomicU64::new(0),
        }
    }

    pub(crate) fn start(&self, now: u64) {
        self.started.store(now.saturating_add(1), Relaxed);
    }

    fn stop(&self, now: u64) {
        let started = self.started.swap(0, Relaxed);
        let charged = self.charged_ns.load(Relaxed);
        self.charged_ns
            .store(charged.saturating_add(elapsed(started, now)), Relaxed);
    }

    fn read(&self, now: u64) -> u64 {
        self.charged_ns
            .load(Relaxed)
            .saturating_add(elapsed(self.started.load(Relaxed), now))
    }
}

fn elapsed(started: u64, now: u64) -> u64 {
    match started.checked_sub(1) {
        Some(start) => now.saturating_sub(start),
        None => 0,
    }
}

pub(crate) fn switch(from: &Thread, to: &Thread) {
    let now = time::now_ns();
    from.module_runtime.stop(now);
    to.module_runtime.start(now);
}

pub(super) extern "C" fn current_runtime_ns() -> u64 {
    sched::with_current_thread_nosleep(|thread| thread.module_runtime.read(time::now_ns()))
        .unwrap_or(0)
}

pub(super) extern "C" fn trace_runtime_pause(pause: bool) {
    sched::with_current_thread_nosleep(|thread| {
        let now = time::now_ns();
        if pause {
            thread.module_runtime.stop(now);
        } else {
            thread.module_runtime.start(now);
        }
    });
}
