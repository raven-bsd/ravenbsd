// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Writer admission and quiescence, shared with the host interleaving tests.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// One writer generation gate and an announcement for every supported logical CPU.
pub struct WriterGate<const CPUS: usize> {
    token: AtomicU64,
    last: AtomicU64,
    writers: [AtomicBool; CPUS],
}

/// An admitted writer. The caller must keep its CPU pinned until this guard is dropped.
pub struct Writer<'a> {
    active: &'a AtomicBool,
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        self.active.store(false, Ordering::SeqCst);
    }
}

impl<const CPUS: usize> Default for WriterGate<CPUS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const CPUS: usize> WriterGate<CPUS> {
    /// Create a disabled gate.
    pub const fn new() -> Self {
        Self {
            token: AtomicU64::new(0),
            last: AtomicU64::new(0),
            writers: [const { AtomicBool::new(false) }; CPUS],
        }
    }

    /// Read the admission generation before preparing scalar metadata.
    #[must_use]
    pub fn token(&self) -> u64 {
        self.token.load(Ordering::SeqCst)
    }

    /// Open with a fresh token. Serialized consumer control must own all open/close calls.
    /// Returns false if already armed, not quiescent, or the token was ever used.
    pub fn open(&self, token: u64) -> bool {
        if token == 0
            || self.token() != 0
            || token <= self.last.load(Ordering::SeqCst)
            || !self.quiescent()
        {
            return false;
        }
        self.last.store(token, Ordering::SeqCst);
        self.token.store(token, Ordering::SeqCst);
        true
    }

    /// Close admission before checking quiescence.
    pub fn close(&self) {
        self.token.store(0, Ordering::SeqCst);
    }

    /// Test whether all publishers that passed admission have left.
    /// Call only after closing admission; a late announcement still rechecks the token.
    #[must_use]
    pub fn quiescent(&self) -> bool {
        self.writers.iter().all(|w| !w.load(Ordering::SeqCst))
    }

    /// Announce and validate a writer on a CPU pinned by the caller.
    /// No slot write or counter mutation is allowed before this returns `Some`.
    pub fn admit(&self, cpu: usize, expected: u64) -> Option<Writer<'_>> {
        if expected == 0 {
            return None;
        }
        let active = self.writers.get(cpu)?;
        active
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        let guard = Writer { active };
        if self.token() != expected {
            return None;
        }
        Some(guard)
    }
}

#[cfg(test)]
#[path = "capture_gate_ut.rs"]
mod tests;
