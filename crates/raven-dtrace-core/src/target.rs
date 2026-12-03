// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Per-process/thread trace target for the syscall provider (K600-150).
//!
//! One process id and one thread id select the records the provider writes; zero in either
//! field is a wildcard, and [`Target::NONE`] (both zero) traces every process. The pair is
//! stored as one 64-bit word so a consumer never observes a half-updated filter.

/// An optional process/thread filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Target {
    /// Process id to match; zero matches every process.
    pub pid: u32,
    /// Thread id to match; zero matches every thread.
    pub tid: u32,
    /// Follow the process's direct children (their parent id is the target pid).
    pub follow: bool,
}

impl Target {
    /// Trace every process and thread.
    #[allow(dead_code)] // the consumer clears the filter with it; the kernel stores a raw word
    pub const NONE: Self = Self {
        pid: 0,
        tid: 0,
        follow: false,
    };

    /// Build a target; zero fields are wildcards.
    #[must_use]
    pub const fn new(pid: u32, tid: u32) -> Self {
        Self {
            pid,
            tid,
            follow: false,
        }
    }

    /// Build a target that also matches the target process's direct children.
    #[allow(dead_code)] // the consumer builds it; the kernel sets follow from the syscall flags
    #[must_use]
    pub const fn following(pid: u32, tid: u32) -> Self {
        Self {
            pid,
            tid,
            follow: true,
        }
    }

    /// True when at least one field selects something.
    #[allow(dead_code)] // the consumer checks whether a target is installed
    #[must_use]
    pub const fn is_set(self) -> bool {
        self.pid != 0 || self.tid != 0
    }

    /// True when a record from `pid`/`tid` belongs to this target.
    #[must_use]
    pub const fn matches(self, pid: u32, tid: u32) -> bool {
        (self.pid == 0 || self.pid == pid) && (self.tid == 0 || self.tid == tid)
    }

    /// True when the record belongs to the target or, with `follow`, to one of its children.
    #[must_use]
    pub const fn matches_record(self, pid: u32, tid: u32, ppid: u32) -> bool {
        self.matches(pid, tid) || (self.follow && self.pid != 0 && ppid == self.pid)
    }

    /// Pack the pair into one atomic word: pid in the low half, tid in the high half.
    #[must_use]
    pub const fn encode(self) -> u64 {
        ((self.tid as u64) << 32) | self.pid as u64
    }

    /// Unpack a word written by [`Target::encode`]. The `follow` flag is stored separately.
    #[must_use]
    pub const fn decode(word: u64) -> Self {
        Self {
            pid: word as u32,
            tid: (word >> 32) as u32,
            follow: false,
        }
    }
}

#[cfg(test)]
#[path = "target_ut.rs"]
mod tests;
