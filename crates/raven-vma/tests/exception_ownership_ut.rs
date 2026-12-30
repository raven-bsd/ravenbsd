// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Allocation-instrumented KM01-AR-07 regression for VMA split removal.
//!
//! This reproduces the reviewer's split-with-following-entry counterexample: two initial
//! entries, enough spare capacity for the one-entry growth, removing the middle page of the
//! first area. The replacement iterator is non-final (a following entry must move), which made
//! `Vec::splice` collect the second fragment in a temporary allocation despite the reserved
//! destination capacity. No allocation is permitted after the retirement mutation begins.

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use raven_vma::{Backing, PAGE_SIZE, Vmas};
use std::alloc::System;

struct CountingAlloc;

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every method forwards to the system allocator with the caller's unchanged contract;
// the counter only observes allocations during the instrumented section.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Acquire) {
            ALLOCATIONS.fetch_add(1, Ordering::AcqRel);
        }
        // SAFETY: the caller upholds the global allocator contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the pointer came from this allocator with this layout.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Acquire) {
            ALLOCATIONS.fetch_add(1, Ordering::AcqRel);
        }
        // SAFETY: the caller upholds the global allocator contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Acquire) {
            ALLOCATIONS.fetch_add(1, Ordering::AcqRel);
        }
        // SAFETY: the pointer came from this allocator with this layout.
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAlloc = CountingAlloc;

#[test]
fn split_with_following_entry_performs_zero_allocations() {
    const LOW: u64 = 0x1000;
    const HIGH: u64 = 0x1000_0000;

    let mut tree = Vmas::new(LOW..HIGH);
    // Exact reviewer shape: two initial entries and spare capacity for the +1 split growth.
    tree.insert(LOW + PAGE_SIZE, 3 * PAGE_SIZE, 0b011, Backing::Anonymous)
        .expect("first area");
    tree.insert(LOW + 4 * PAGE_SIZE, PAGE_SIZE, 0b011, Backing::Anonymous)
        .expect("following area");

    ALLOCATIONS.store(0, Ordering::SeqCst);
    COUNTING.store(true, Ordering::SeqCst);
    let result = tree.remove(LOW + 2 * PAGE_SIZE, PAGE_SIZE);
    COUNTING.store(false, Ordering::SeqCst);
    let allocations = ALLOCATIONS.load(Ordering::SeqCst);

    assert_eq!(result, Ok(1));
    assert_eq!(
        allocations, 0,
        "non-final split with a following entry must not allocate after mutation"
    );
    assert_eq!(tree.len(), 3);
    let left = tree.find(LOW + PAGE_SIZE).expect("left fragment");
    assert_eq!(left.start(), LOW + PAGE_SIZE);
    assert_eq!(left.len(), PAGE_SIZE);
    assert!(tree.find(LOW + 2 * PAGE_SIZE).is_none());
    let right = tree.find(LOW + 3 * PAGE_SIZE).expect("right fragment");
    assert_eq!(right.start(), LOW + 3 * PAGE_SIZE);
    assert_eq!(right.len(), PAGE_SIZE);
    let following = tree.find(LOW + 4 * PAGE_SIZE).expect("following entry");
    assert_eq!(following.start(), LOW + 4 * PAGE_SIZE);
    assert_eq!(following.len(), PAGE_SIZE);
}
