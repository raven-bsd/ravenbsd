// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Concurrent publication and final release of kernel-owned storage.

use raven_kmem::{KmemError, Shared, SharedReservation};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::{
    Barrier,
    atomic::{AtomicUsize, Ordering},
};

thread_local! {
    static REFUSE: Cell<bool> = const { Cell::new(false) };
}
struct FailOnce;
#[global_allocator]
static ALLOCATOR: FailOnce = FailOnce;

// SAFETY: successful operations delegate unchanged to the same system allocator.
unsafe impl GlobalAlloc for FailOnce {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSE.with(|f| f.replace(false)) {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller provided a non-zero valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: every successful allocation came from System with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[repr(align(128))]
struct Payload<'a>(&'a AtomicUsize);
impl Drop for Payload<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn failed_storage_drops_unpublished_owners_once() {
    let drops = AtomicUsize::new(0);
    REFUSE.with(|f| f.set(true));
    let failed = Shared::try_new(Payload(&drops));
    assert!(matches!(failed, Err(KmemError::NoMemory)));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(SharedReservation::<Payload>::reserve().unwrap());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    let reservation = SharedReservation::reserve().unwrap();
    REFUSE.with(|f| f.set(true));
    let live = reservation.init(Payload(&drops));
    let weak = Shared::downgrade(&live);
    let another = weak.clone().upgrade();
    // Disarm before formatting any assertion, including a failed upgrade.
    // Otherwise an ownership regression can refuse the test runner's panic.
    assert!(REFUSE.with(|f| f.replace(false)));
    let another = another.unwrap();
    assert!(Shared::ptr_eq(&live, &another));
    REFUSE.with(|f| f.set(true));
    let transferred = Shared::into_inner(live);
    drop(another);
    assert!(REFUSE.with(|f| f.replace(false)));
    assert!(transferred.is_none());
    assert!(weak.upgrade().is_none());
    assert_eq!(drops.load(Ordering::SeqCst), 2);
}

#[test]
fn concurrent_last_close_transfers_exactly_once() {
    let drops = AtomicUsize::new(0);
    let owners = AtomicUsize::new(0);
    let start = Barrier::new(8);
    let live = Shared::try_new(Payload(&drops)).unwrap();
    let weak = Shared::downgrade(&live);
    std::thread::scope(|scope| {
        for _ in 1..8 {
            let copy = live.clone();
            let (start, owners) = (&start, &owners);
            scope.spawn(move || {
                start.wait();
                if Shared::into_inner(copy).is_some() {
                    owners.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
        start.wait();
        if Shared::into_inner(live).is_some() {
            owners.fetch_add(1, Ordering::SeqCst);
        }
    });
    assert_eq!(owners.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(weak.upgrade().is_none());
}

#[test]
fn upgrades_never_resurrect_a_dropped_value() {
    let drops = AtomicUsize::new(0);
    let start = Barrier::new(5);
    let live = Shared::try_new(Payload(&drops)).unwrap();
    let weak = Shared::downgrade(&live);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let first = weak.upgrade().unwrap();
                start.wait();
                drop(first);
                for _ in 0..10000 {
                    let Some(owner) = weak.upgrade() else { break };
                    assert_eq!(owner.0.load(Ordering::Acquire), 0);
                }
            });
        }
        start.wait();
        drop(live);
    });
    assert_eq!(weak.strong_count(), 0);
    assert!(weak.upgrade().is_none());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}
