// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Receiver admission: an unpublished request/attachment stays with the
//! producer if either its rights node or its handle slot cannot be allocated.

use raven_abi::{errno::Errno, types::Rights};
use raven_handles::{HandleTable, LineageNode, live_lineage_nodes};
use raven_kmem::Shared;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static ORDINAL: Cell<usize> = const { Cell::new(0) };
}
struct Fail;
#[global_allocator]
static ALLOCATOR: Fail = Fail;

// SAFETY: all successful operations use System and the original layout.
unsafe impl GlobalAlloc for Fail {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ORDINAL.with(|n| n.replace(n.get().saturating_sub(1))) == 1 {
            return std::ptr::null_mut();
        }
        // SAFETY: the allocator caller supplied a valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: System owns all successful allocations.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn failed_admission_keeps_queued_owner_and_no_published_reference() {
    let queued = Shared::try_new(42).unwrap();
    let parent = LineageNode::root(Rights::ALL).unwrap();
    let baseline = live_lineage_nodes();
    for derived in [false, true] {
        for allocation in 1..=2 {
            let mut receiver = HandleTable::new();
            let deliver = |table: &mut HandleTable<_>| {
                if derived {
                    table.insert_derived(queued.clone(), Rights::READ, &parent)
                } else {
                    table.insert(queued.clone(), Rights::WRITE)
                }
            };
            ORDINAL.with(|n| n.set(allocation));
            let failed = deliver(&mut receiver);
            ORDINAL.with(|n| n.set(0));
            assert_eq!(failed, Err(Errno::ENOMEM));
            assert!(receiver.is_empty());
            assert_eq!(Shared::strong_count(&queued), 1);
            assert_eq!(Shared::strong_count(&parent), 1);
            assert_eq!(live_lineage_nodes(), baseline);
            let handle = deliver(&mut receiver).unwrap();
            let held = receiver.take(handle).unwrap();
            assert!(Shared::ptr_eq(&queued, &held));
            assert_eq!(receiver.rights(handle), Err(Errno::EBADF));
            assert_eq!(live_lineage_nodes(), baseline);
            drop(held);
            assert_eq!(Shared::strong_count(&queued), 1);
        }
    }
}
