// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The target global allocator for the `alloc`-backed C52 views.
//!
//! The loader's own objects use `ldalloc`; the `raven-libc-elf` views allocate through the
//! global allocator. A fixed pool cannot cover large shared objects such as `libcrypto`, so
//! this is a page-mapped bump allocator: it starts with a small demand-grown chunk, grows later
//! chunks geometrically and sizes a chunk for a large individual request. The loader never
//! frees its views, so `dealloc` is a no-op; the pages are reclaimed when the process exits.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::ldheap::LdHeap;
use crate::raw::sys;

/// `Handle::NONE` is the anonymous-object marker in `MAP`.
const NONE: usize = u32::MAX as usize;
/// `Handle::SELF_PROC` is zero in the Raven ABI.
const SELF: usize = 0;
/// `MAP`/`PROTECT` read protection.
const PROT_READ: usize = 1;
/// `MAP`/`PROTECT` write protection.
const PROT_WRITE: usize = 2;

/// Serialises the bump state and the map syscall.
static LOCK: AtomicBool = AtomicBool::new(false);

struct HeapCell(UnsafeCell<LdHeap>);

// SAFETY: every access to the cell is serialised by `LOCK`; the allocator never hands out
// references across a lock release.
unsafe impl Sync for HeapCell {}

static HEAP: HeapCell = HeapCell(UnsafeCell::new(LdHeap::new()));

fn lock() {
    while LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

fn unlock() {
    LOCK.store(false, Ordering::Release);
}

fn map_chunk(len: usize) -> Option<usize> {
    // SAFETY: the arguments are the anonymous RW `MAP` form; the kernel validates the length
    // and picks a free address because `addr` is a zero hint and `MAP_FIXED` is clear.
    let address = unsafe { sys::syscall6(sys::MAP, SELF, NONE, 0, 0, len, PROT_READ | PROT_WRITE) };
    usize::try_from(address)
        .ok()
        .filter(|address| *address != 0)
}

/// The target allocator.
pub struct LdGlobalAlloc;

// SAFETY: every allocation is serialised by `LOCK`, lies inside a mapped anonymous chunk and
// is never reused after free because `dealloc` is the loader's process-lifetime no-op.
unsafe impl GlobalAlloc for LdGlobalAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        lock();
        // SAFETY: `LOCK` serialises access to the heap cell for the whole allocation.
        let address = unsafe { (*HEAP.0.get()).alloc(layout, map_chunk) };
        unlock();
        address.map_or(core::ptr::null_mut(), |address| address as *mut u8)
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOC: LdGlobalAlloc = LdGlobalAlloc;
