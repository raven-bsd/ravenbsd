// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host contract tests for S905: allocation-free `EAGAIN`, a reused thread record,
//! and a bucket hash that spreads both key components.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::alloc::{GlobalAlloc, Layout, System};

use raven_abi::errno::Errno;
use raven_abi::types::futex as futex_op;

use super::{Process, SyscallFrame, Thread, dispatch, set_current_thread, waiters_len};
use super::{WaitQueue, futex, process};

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

struct CountingAllocator;

// SAFETY: the wrapper forwards every request to the system allocator unchanged and only counts.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller honours the `GlobalAlloc` contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller honours the `GlobalAlloc` contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller honours the `GlobalAlloc` contract.
        unsafe { System.realloc(pointer, layout, new_size) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller honours the `GlobalAlloc` contract.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn allocations() -> usize {
    ALLOCATIONS.load(Ordering::Relaxed)
}

fn current_thread() -> Arc<Thread> {
    let process = Arc::new(Process::new(9));
    process::set_current(Arc::clone(&process));
    let thread = Arc::new(Thread::new(11, process));
    set_current_thread(Arc::clone(&thread));
    thread
}

fn wait_frame(word: &AtomicU32, expected: u32) -> SyscallFrame {
    SyscallFrame {
        rdi: word as *const AtomicU32 as u64,
        rsi: u64::from(futex_op::WAIT | futex_op::PRIVATE),
        rdx: u64::from(expected),
        r10: 0,
        r8: 0,
    }
}

#[test]
fn eagain_wait_allocates_nothing() {
    let _thread = current_thread();
    let word = AtomicU32::new(0);
    let frame = wait_frame(&word, 1);
    let before = allocations();
    let result = dispatch(&frame);
    let after = allocations();
    assert_eq!(result, Err(Errno::EAGAIN));
    assert_eq!(
        after.saturating_sub(before),
        0,
        "an EAGAIN futex mismatch paid {} heap allocations",
        after.saturating_sub(before)
    );
    assert_eq!(waiters_len(), 0);
}

#[test]
fn blocking_wait_reuses_the_thread_record() {
    let _thread = current_thread();
    let word = AtomicU32::new(0);
    let frame = wait_frame(&word, 0);
    assert_eq!(dispatch(&frame), Ok(0));
    assert_eq!(waiters_len(), 0);
    let before = allocations();
    assert_eq!(dispatch(&frame), Ok(0));
    let after = allocations();
    assert_eq!(
        after.saturating_sub(before),
        0,
        "the second blocking wait paid {} heap allocations instead of reusing its record",
        after.saturating_sub(before)
    );
    assert_eq!(waiters_len(), 0);
}

#[test]
fn bucket_hash_spreads_addresses_and_space_keys() {
    let base = 0x0000_7f00_0000_0000u64;
    let mut counts = [0usize; 256];
    for index in 0..1000u64 {
        let address = base.wrapping_add(index.wrapping_mul(4));
        let bucket = futex::bucket_index(99, address);
        counts[bucket] = counts[bucket].saturating_add(1);
    }
    let distinct = counts.iter().filter(|count| **count != 0).count();
    let max = counts.iter().copied().max().unwrap_or(0);
    assert!(
        distinct >= 220,
        "one private key collapsed into {distinct} buckets (max occupancy {max})"
    );
    assert!(max <= 20, "one bucket held {max} of 1000 addresses");

    let mut space_buckets = [false; 256];
    for space in 0..256u64 {
        space_buckets[futex::bucket_index(space, base)] = true;
    }
    let space_distinct = space_buckets.iter().filter(|used| **used).count();
    assert!(
        space_distinct >= 240,
        "256 independent space keys collapsed into {space_distinct} buckets"
    );
}

#[test]
fn distinct_buckets_need_a_single_inspection() {
    let _thread = current_thread();
    let queues: Vec<WaitQueue> = (0..256).map(|_| WaitQueue::new()).collect();
    let space = 99u64;
    let base = 0x0000_7f00_0000_0000u64;
    for index in 0..32u64 {
        let address = base.wrapping_add(index.wrapping_mul(4));
        let queue = &queues[futex::bucket_index(space, address)];
        assert_eq!(
            queue.enqueue_if(space, address, || Ok(true)),
            Ok(true),
            "enqueue failed"
        );
    }
    let mut inspections = 0usize;
    let mut max_occupancy = 0usize;
    for index in (0..32u64).rev() {
        let address = base.wrapping_add(index.wrapping_mul(4));
        let queue = &queues[futex::bucket_index(space, address)];
        max_occupancy = max_occupancy.max(queue.len());
        inspections = inspections.saturating_add(queue.wake_counted(space, address, 1).1);
    }
    assert!(
        max_occupancy <= 4,
        "32 independent futexes shared one bucket: max occupancy {max_occupancy}"
    );
    assert!(
        inspections <= 64,
        "waking 32 independent futexes inspected {inspections} queue entries"
    );
}
