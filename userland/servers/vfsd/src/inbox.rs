// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Single-consumer FIFO for a provider worker.
use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(target_os = "none")]
use raven_rt::sync::Mutex;
#[cfg(test)]
use std::sync::Mutex;

pub(crate) struct Inbox<T> {
    queue: Mutex<VecDeque<T>>,
    pub(crate) waiting: AtomicU32,
}

impl<T> Inbox<T> {
    pub(crate) fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            waiting: AtomicU32::new(0),
        }
    }

    fn lock(&self) -> impl core::ops::DerefMut<Target = VecDeque<T>> + '_ {
        let queue = self.queue.lock();
        #[cfg(test)]
        let queue = queue.unwrap();
        queue
    }

    pub(crate) fn push(&self, job: T) -> bool {
        let mut queue = self.lock();
        queue.push_back(job);
        // Only the first arrival after an empty check owes a wake.
        // The worker never parks while there is work in the queue.
        self.waiting.swap(0, Ordering::Release) != 0
    }

    pub(crate) fn take(&self) -> Option<T> {
        let mut queue = self.lock();
        let job = queue.pop_front();
        if job.is_none() {
            // Arm before unlocking. A racing producer either changes the
            // word before the futex comparison or wakes the queued waiter.
            self.waiting.store(1, Ordering::Release);
        }
        job
    }
}

#[cfg(test)]
#[path = "inbox_ut.rs"]
mod tests;
