// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Allocation audit for the module mutex and IPC paths used during exec.

use raven_turnstile::{Donation, Priority};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static COUNT: Cell<Option<usize>> = const { Cell::new(None) };
}
struct Audit;
#[global_allocator]
static ALLOCATOR: Audit = Audit;

// SAFETY: count only; leave allocation and deallocation to the system.
unsafe impl GlobalAlloc for Audit {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNT.with(|c| c.set(c.get().map(|n| n + 1)));
        // SAFETY: the caller supplied a valid allocation layout.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: this exact pointer and layout came from System.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn reserved_mutex_handoff_donation_and_exit_do_not_allocate() {
    let mut graph = Donation::new();
    for tid in 1..=64 {
        graph
            .register(tid, Priority::new(if tid == 64 { 1 } else { 80 }))
            .unwrap();
    }
    graph.init_lock(70);
    graph.init_lock(71);
    COUNT.with(|c| c.set(Some(0)));
    for _ in 0..3 {
        graph.acquire(70, 1).unwrap();
        graph.acquire(71, 2).unwrap();
        graph.block(70, 2).unwrap();
        for waiter in 3..64 {
            graph.block(71, waiter).unwrap();
        }
        graph.begin_call(64, 2).unwrap();
        assert_eq!(graph.effective_priority(1), Some(Priority::new(1)));
        graph.end_call(64, 2).unwrap();
        assert_eq!(graph.effective_priority(1), Some(Priority::new(80)));
        assert_eq!(graph.wake_one(70), Some(2));
        assert_eq!(graph.wake_one(70), None);
        graph.cancel(71, 7);
        for waiter in (3..64).filter(|n| *n != 7) {
            assert_eq!(graph.wake_one(71), Some(waiter));
        }
        assert_eq!(graph.wake_one(71), None);
    }
    graph.acquire(70, 1).unwrap();
    graph.block(70, 64).unwrap();
    assert!(graph.unregister(64));
    assert_eq!(graph.effective_priority(1), Some(Priority::new(80)));
    assert!(graph.unregister(1));
    graph.destroy_lock(70);
    graph.destroy_lock(71);
    let allocations = COUNT.with(|c| c.replace(None));
    assert_eq!(allocations, Some(0), "retirement allocations");
    graph.check_invariants().unwrap();
    #[cfg(feature = "lockstat")]
    assert_eq!(graph.stats(70).immediate_acquisitions, 4);
}
