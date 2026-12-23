// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Retained configuration snapshots with the OpenBSD `asr_check_reload` delay.
//!
//! `asr.c` keeps one parsed resolver context per resolver and re-reads
//! `/etc/resolv.conf` at most once per `RELOAD_DELAY` (15 s). The closed NSS/resolver
//! model here keeps the same shape without a global mutable object: each config file
//! has one fixed-capacity snapshot whose bytes are only replaced after the delay.
//!
//! A snapshot is a seqlock over an `AtomicU8` array, so it needs no `unsafe` and no
//! allocator in the static. A writer holds `writer`, marks `seq` odd, stores the bytes
//! and publishes an even `seq`; a reader retries when the sequence moved. The resolver
//! is single-threaded until C57, but the sequence still prevents a torn read from a
//! re-entrant writer.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::{Errno, FileSource};

/// The OpenBSD `asr.c` reload delay: 15 seconds.
pub const RELOAD_DELAY_MS: u64 = 15_000;

/// The largest configuration file kept in a snapshot.
///
/// The closed NSS files are bounded by their parser limits; a larger file is returned
/// directly and not retained, so behaviour is unchanged for an oversized file.
pub const SNAPSHOT_MAX: usize = 64 * 1024;

/// One resolver's retained files. Separate sources may have unrelated clocks,
/// search policies and file contents even when the path strings are identical.
#[derive(Default)]
pub struct Snapshots {
    nsswitch: Snapshot,
    hosts: Snapshot,
    resolv: Snapshot,
}

impl Snapshots {
    /// Empty storage for the platform's static file source.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            nsswitch: Snapshot::new(),
            hosts: Snapshot::new(),
            resolv: Snapshot::new(),
        }
    }
}

/// Pair each resolver file with its own snapshot.
pub enum Config {
    /// Name service policy.
    Nsswitch,
    /// Local address database.
    Hosts,
    /// DNS servers and search options.
    Resolv,
}

impl Config {
    /// Apply the reload interval when the source owns retained storage.
    pub fn read(self, fs: &dyn FileSource, max: usize, now_ms: u64) -> Result<Vec<u8>, Errno> {
        let snapshots = fs.snapshots();
        let (path, slot) = match self {
            Self::Nsswitch => ("/etc/nsswitch.conf", snapshots.map(|s| &s.nsswitch)),
            Self::Hosts => ("/etc/hosts", snapshots.map(|s| &s.hosts)),
            Self::Resolv => ("/etc/resolv.conf", snapshots.map(|s| &s.resolv)),
        };
        match slot {
            Some(snapshot) => load(snapshot, fs, path, max, now_ms),
            None => fs.read_file(path, max),
        }
    }
}

/// One retained configuration-file snapshot.
pub struct Snapshot {
    writer: AtomicBool,
    sequence: AtomicU32,
    loaded: AtomicBool,
    stamp: AtomicU64,
    len: AtomicUsize,
    bytes: [AtomicU8; SNAPSHOT_MAX],
}

impl Snapshot {
    /// An empty snapshot.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            writer: AtomicBool::new(false),
            sequence: AtomicU32::new(0),
            loaded: AtomicBool::new(false),
            stamp: AtomicU64::new(0),
            len: AtomicUsize::new(0),
            bytes: [const { AtomicU8::new(0) }; SNAPSHOT_MAX],
        }
    }

    fn read(&self) -> Option<Vec<u8>> {
        loop {
            let first = self.sequence.load(Ordering::Acquire);
            if first & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            let len = self.len.load(Ordering::Acquire);
            if len > SNAPSHOT_MAX {
                return None;
            }
            let mut out = Vec::new();
            if out.try_reserve_exact(len).is_err() {
                return None;
            }
            for index in 0..len {
                let byte = self.bytes.get(index)?.load(Ordering::Relaxed);
                out.push(byte);
            }
            if self.sequence.load(Ordering::Acquire) == first {
                return Some(out);
            }
        }
    }

    fn write(&self, data: &[u8]) -> bool {
        if data.len() > SNAPSHOT_MAX {
            return false;
        }
        while self
            .writer
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let first = self.sequence.load(Ordering::Relaxed) & !1;
        self.sequence
            .store(first.wrapping_add(1), Ordering::Release);
        for (index, byte) in data.iter().enumerate() {
            if let Some(slot) = self.bytes.get(index) {
                slot.store(*byte, Ordering::Relaxed);
            }
        }
        self.len.store(data.len(), Ordering::Release);
        self.sequence
            .store(first.wrapping_add(2), Ordering::Release);
        self.writer.store(false, Ordering::Release);
        true
    }
}

impl Default for Snapshot {
    fn default() -> Self {
        Self::new()
    }
}

/// Read `path` through `snapshot`, honouring the donor reload delay.
///
/// The first call reads the file. A call less than [`RELOAD_DELAY_MS`] after the last
/// read returns the snapshot without touching the file. When a read is due and the
/// file cannot be opened, the previous snapshot is retained, as `asr_check_reload`
/// leaves the old context in place.
pub fn load(
    snapshot: &Snapshot,
    fs: &dyn FileSource,
    path: &str,
    max: usize,
    now_ms: u64,
) -> Result<Vec<u8>, Errno> {
    if snapshot.loaded.load(Ordering::Acquire) {
        let stamp = snapshot.stamp.load(Ordering::Acquire);
        if now_ms.wrapping_sub(stamp) < RELOAD_DELAY_MS
            && let Some(bytes) = snapshot.read()
        {
            return Ok(bytes);
        }
    }
    snapshot.stamp.store(now_ms, Ordering::Release);
    match fs.read_file(path, max) {
        Ok(bytes) => {
            if snapshot.write(&bytes) {
                snapshot.loaded.store(true, Ordering::Release);
            }
            Ok(bytes)
        }
        Err(errno) => {
            if snapshot.loaded.load(Ordering::Acquire) {
                snapshot.read().ok_or(errno)
            } else {
                Err(errno)
            }
        }
    }
}

#[cfg(test)]
#[path = "retained_ut.rs"]
mod tests;
