// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The caller invariant that replaces the provider's removed live-mapping registry.
//!
//! `SysPageProvider` no longer keeps a fixed table of the ranges it mapped (OpenBSD
//! `lib/libc/stdlib/malloc.c` `map()`/`unmap()` do not either). The safety property that only
//! ranges the provider created reach `unmap`/`protect` now rests on the allocator: every call
//! names a live range this provider returned. This recording provider fails the test on any
//! other call and drives the hardened backend through the paths that map, unmap and protect:
//! chunk pages, page allocations, page trimming, realloc and aligned allocations.

#![allow(clippy::undocumented_unsafe_blocks)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{SpinLock, TestEntropy, TestPlatform};
use raven_libc_malloc::{Hardened, Heap, PageProvider};

/// One live provider mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mapping {
    addr: usize,
    len: usize,
}

/// The leaked arena, released when the last provider clone drops.
#[derive(Debug)]
struct Arena {
    base: usize,
    len: usize,
}

impl Drop for Arena {
    fn drop(&mut self) {
        let layout = std::alloc::Layout::from_size_align(self.len, 4096).expect("layout");
        // SAFETY: the block was allocated by `alloc_zeroed` with this exact layout.
        unsafe { std::alloc::dealloc(self.base as *mut u8, layout) };
    }
}

#[derive(Debug, Default)]
struct State {
    live: Mutex<Vec<Mapping>>,
    used: AtomicUsize,
    violations: AtomicUsize,
    unmaps: AtomicUsize,
}

/// A page provider that asserts the allocator's range ownership on every call.
#[derive(Clone, Debug)]
struct Recording {
    arena: Arc<Arena>,
    state: Arc<State>,
}

impl Recording {
    fn new(len: usize) -> Self {
        let layout = std::alloc::Layout::from_size_align(len, 4096).expect("layout");
        // SAFETY: the layout has a non-zero size and a page alignment.
        let base = unsafe { std::alloc::alloc_zeroed(layout) };
        assert!(!base.is_null(), "recording arena");
        Self {
            arena: Arc::new(Arena {
                base: base as usize,
                len,
            }),
            state: Arc::new(State::default()),
        }
    }

    fn violations(&self) -> usize {
        self.state.violations.load(Ordering::Relaxed)
    }

    fn live(&self) -> usize {
        self.state.live.lock().expect("live table").len()
    }

    fn unmaps(&self) -> usize {
        self.state.unmaps.load(Ordering::Relaxed)
    }

    fn push(&self, addr: usize, len: usize) -> Option<usize> {
        self.state
            .live
            .lock()
            .expect("live table")
            .push(Mapping { addr, len });
        Some(addr)
    }
}

fn covers(live: &[Mapping], addr: usize, end: usize) -> bool {
    if end <= addr {
        return false;
    }
    let mut ranges: Vec<(usize, usize)> = live
        .iter()
        .filter_map(|map| {
            let start = map.addr.max(addr);
            let stop = map.addr.saturating_add(map.len).min(end);
            (stop > start).then_some((start, stop))
        })
        .collect();
    ranges.sort_unstable();
    let mut cursor = addr;
    for (start, stop) in ranges {
        if start > cursor {
            break;
        }
        if stop > cursor {
            cursor = stop;
        }
        if cursor >= end {
            return true;
        }
    }
    false
}

/// Remove `[addr, end)` from one recorded mapping, keeping the parts that remain mapped.
fn subtract(map: Mapping, addr: usize, end: usize, out: &mut Vec<Mapping>) {
    let map_end = map.addr.saturating_add(map.len);
    if end <= map.addr || addr >= map_end {
        out.push(map);
        return;
    }
    if map.addr < addr {
        out.push(Mapping {
            addr: map.addr,
            len: addr - map.addr,
        });
    }
    if map_end > end {
        out.push(Mapping {
            addr: end,
            len: map_end - end,
        });
    }
}

impl PageProvider for Recording {
    fn page_size(&self) -> usize {
        4096
    }

    fn map_pages(&self, len: usize, align: usize, _prot: u8) -> Option<usize> {
        let used = self.state.used.load(Ordering::Relaxed);
        let aligned = (self.arena.base + used + align - 1) & !(align - 1);
        let start = aligned.checked_sub(self.arena.base)?;
        if start.checked_add(len)? > self.arena.len {
            return None;
        }
        self.state.used.store(start + len, Ordering::Relaxed);
        self.push(aligned, len)
    }

    fn map_exact(&self, hint: usize, len: usize) -> Option<usize> {
        let used = self.state.used.load(Ordering::Relaxed);
        if hint != self.arena.base + used || used.checked_add(len)? > self.arena.len {
            return None;
        }
        self.state.used.store(used + len, Ordering::Relaxed);
        self.push(hint, len)
    }

    fn unmap(&self, addr: usize, len: usize) -> bool {
        self.state.unmaps.fetch_add(1, Ordering::Relaxed);
        if len == 0 || !addr.is_multiple_of(4096) || !len.is_multiple_of(4096) {
            self.state.violations.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let end = addr.saturating_add(len);
        let mut live = self.state.live.lock().expect("live table");
        if !covers(&live, addr, end) {
            drop(live);
            self.state.violations.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let mut next = Vec::with_capacity(live.len().saturating_add(1));
        for map in live.drain(..) {
            subtract(map, addr, end, &mut next);
        }
        *live = next;
        true
    }

    fn protect(&self, addr: usize, len: usize, _prot: u8) -> bool {
        if len == 0 || !addr.is_multiple_of(4096) || !len.is_multiple_of(4096) {
            self.state.violations.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let end = addr.saturating_add(len);
        let live = self.state.live.lock().expect("live table");
        let inside = covers(&live, addr, end);
        drop(live);
        if !inside {
            self.state.violations.fetch_add(1, Ordering::Relaxed);
        }
        inside
    }

    fn seal(&self, _addr: usize, _len: usize) -> bool {
        true
    }
}

#[test]
fn hardened_backend_only_unmaps_and_protects_its_own_live_ranges() {
    let provider = Recording::new(64 * 1024 * 1024);
    let heap = Hardened::new(
        provider.clone(),
        SpinLock::new(),
        TestEntropy::new(0x5eed),
        TestPlatform::new(1),
        b"",
    );

    // Chunk pages: the hardened backend maps one 4 KiB page per bucket and unmaps a page when
    // its last chunk is freed. This is the path that fills the former fixed registry.
    let mut blocks = std::vec::Vec::new();
    for _ in 0..1024 {
        let block = heap.malloc(24);
        assert_ne!(block, 0, "chunk allocation");
        // SAFETY: the allocator contract; the block is written within its size and freed below.
        unsafe { core::ptr::write_bytes(block as *mut u8, 0x5a, 24) };
        blocks.push(block);
    }
    for block in blocks {
        heap.free(block);
    }

    // Page allocations and their unmap path.
    let mut pages = std::vec::Vec::new();
    for _ in 0..16 {
        let block = heap.malloc(9000);
        assert_ne!(block, 0, "page allocation");
        // SAFETY: the allocator contract; the block is written within its size and freed below.
        unsafe { core::ptr::write_bytes(block as *mut u8, 0x3c, 9000) };
        pages.push(block);
    }
    for block in pages {
        heap.free(block);
    }

    // Realloc over the small-chunk and page paths, and aligned allocation.
    let block = heap.malloc(32);
    assert_ne!(block, 0);
    let grown = heap.realloc(block, 8192);
    assert_ne!(grown, 0);
    let shrunk = heap.realloc(grown, 48);
    assert_ne!(shrunk, 0);
    heap.free(shrunk);

    let aligned = heap.memalign(8192, 4096);
    assert_ne!(aligned, 0);
    heap.free(aligned);

    // Trim releases every cached page through the provider.
    let _ = heap.trim();

    assert_eq!(
        provider.violations(),
        0,
        "the allocator named a range the provider did not map"
    );
    assert!(provider.unmaps() > 0, "the unmap path must be exercised");
    assert!(
        provider.live() < 1024,
        "the freed chunk pages must have been released"
    );
}
