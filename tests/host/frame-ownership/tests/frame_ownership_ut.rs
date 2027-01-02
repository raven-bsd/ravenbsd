// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host regressions for frame construction authority, rejection-path locking and duplicate
//! release across every allocator inventory.

use raven_frame_ownership::facade::{self, KernelPhysAddr as PhysAddr};
use raven_frame_ownership::{arm_allocation_guard, disarm_allocation_guard};
use std::alloc::{Layout, alloc_zeroed};
use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard, OnceLock};

const PAGE: u64 = 4096;
const ARENA_BYTES: usize = 32 * 1024 * 1024;

static TEST_LOCK: Mutex<()> = Mutex::new(());
static INIT: OnceLock<()> = OnceLock::new();

fn lock() -> MutexGuard<'static, ()> {
    let guard = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    INIT.get_or_init(|| {
        let layout = Layout::from_size_align(ARENA_BYTES, PAGE as usize).expect("arena layout");
        // SAFETY: the aligned zeroed arena lives for the process lifetime.
        let arena = unsafe { alloc_zeroed(layout) };
        assert!(!arena.is_null(), "arena allocation");
        let hhdm = arena as u64;
        facade::set_percpu_enabled(true);
        facade::init(hhdm, 0, ARENA_BYTES as u64).expect("frame allocator init");
    });
    guard
}

fn alloc_frames(count: usize) -> Vec<PhysAddr> {
    let mut frames = Vec::with_capacity(count);
    for _ in 0..count {
        frames.push(facade::alloc_frame().expect("frame allocation"));
    }
    frames
}

fn free_all(frames: &[PhysAddr]) {
    for frame in frames {
        let _ = facade::free_frame(*frame);
    }
}

#[test]
fn rejection_batch_does_not_allocate_under_frame_locks() {
    let _guard = lock();
    let authority = facade::release_authority();
    for count in [9usize, 16, 32] {
        let frames = alloc_frames(count);
        arm_allocation_guard();
        let (freed, rejected) = facade::release_table_frames(&authority, &frames);
        let violations = disarm_allocation_guard();
        free_all(&frames);
        assert_eq!(
            violations, 0,
            "rejection batch of {count} allocated under a frame lock"
        );
        assert_eq!(freed, 0);
        assert_eq!(rejected.len(), frames.len());
    }
}

#[test]
fn published_tables_cannot_regain_construction_ownership() {
    let _guard = lock();
    // Published root table.
    let (root, root_token) = facade::alloc_zeroed_table_frame().expect("root table");
    assert!(facade::mark_table_live(root, root_token));
    assert!(facade::is_table_frame(root));

    // Published child table.
    let (child, child_token) = facade::alloc_zeroed_table_frame().expect("child table");
    assert!(facade::mark_table_live(child, child_token));
    assert!(facade::is_table_frame(child));

    // Detached table.
    let (detached, detached_token) = facade::alloc_zeroed_table_frame().expect("detached table");
    assert!(facade::mark_table_live(detached, detached_token));
    let detach_token = facade::test_detach_table(detached).expect("detach token");
    assert!(facade::is_table_frame(detached));

    // Foreign construction tokens cannot roll back, admit, or unwind any published/detached
    // table; the rejected calls preserve the token so the scratch frame stays cleanable.
    for target in [root, child, detached] {
        let (scratch, token) = facade::alloc_zeroed_table_frame().expect("scratch");
        match facade::rollback_admitted_frame(target, token) {
            Err((failed, token)) if failed == target => {
                facade::free_unlinked_table_frame(scratch, token).expect("scratch unwind");
            }
            _ => panic!("published frame accepted rollback"),
        }
        let (scratch, token) = facade::alloc_zeroed_table_frame().expect("scratch");
        match facade::admit_table_frame(target, token) {
            Err((failed, token)) if failed == target => {
                facade::free_unlinked_table_frame(scratch, token).expect("scratch unwind");
            }
            _ => panic!("published frame accepted admission"),
        }
        let (scratch, token) = facade::alloc_zeroed_table_frame().expect("scratch");
        match facade::free_unlinked_table_frame(target, token) {
            Err((facade::FreeError::TableOwned, token)) => {
                facade::free_unlinked_table_frame(scratch, token).expect("scratch unwind");
            }
            _ => panic!("published frame accepted foreign unwind token"),
        }
    }

    // Genuine failed-admission rollback retains exclusive unwind authority.
    let (scratch, token) = facade::alloc_zeroed_table_frame().expect("scratch");
    let admitted = facade::admit_table_frame(scratch, token).expect("admit");
    let construction =
        facade::rollback_admitted_frame(scratch, admitted).expect("rollback before publish");
    facade::free_unlinked_table_frame(scratch, construction).expect("unwind after rollback");
    assert!(!facade::is_table_frame(scratch));

    // Publication consumes the rollback right permanently.
    let (published, token) = facade::alloc_zeroed_table_frame().expect("published");
    let admitted = facade::admit_table_frame(published, token).expect("admit");
    assert!(facade::publish_admitted_frame(published, admitted));
    let (scratch, token) = facade::alloc_zeroed_table_frame().expect("scratch");
    match facade::free_unlinked_table_frame(published, token) {
        Err((facade::FreeError::TableOwned, token)) => {
            facade::free_unlinked_table_frame(scratch, token).expect("scratch unwind");
        }
        _ => panic!("published frame regained construction ownership"),
    }

    // Release the detached table through the validated authority path.
    let authority = facade::release_authority();
    let (freed, rejected) = facade::release_table_frames(&authority, &[detached]);
    assert_eq!(freed, 1, "detached release");
    assert_eq!(rejected.len(), 0);
    let reattached = facade::mark_table_reattached(detached, detach_token);
    assert!(
        !reattached,
        "detached token is consumed/rejected after release"
    );
    let _ = detached_token;
}

#[test]
fn duplicate_range_return_is_rejected_immediately_after_return() {
    let _guard = lock();
    let frame = facade::alloc_frame().expect("frame");
    facade::free_frame(frame).expect("first free");
    assert_eq!(
        facade::free_frame(frame),
        Err(facade::FreeError::DoubleFree),
        "single duplicate"
    );
    assert_eq!(facade::free_batch(&[frame]).freed, 0, "batch duplicate");
    assert_eq!(facade::free_range(frame.0, PAGE), 0, "range duplicate");
}

#[test]
fn duplicate_returns_after_magazine_refill_are_rejected() {
    let _guard = lock();
    facade::set_percpu_enabled(false);
    facade::set_percpu_enabled(true);
    let victim = facade::alloc_frame().expect("victim");
    facade::free_frame(victim).expect("return victim to cache");
    // Drain the local magazine so the next allocation refills it from the cache.
    let drain = alloc_frames(15);
    let _returned = facade::alloc_frame().expect("refill allocation");
    assert!(
        facade::local_stats().3 > 0,
        "magazine refill must leave cached frames"
    );
    assert_eq!(
        facade::free_frame(victim),
        Err(facade::FreeError::DoubleFree),
        "single duplicate after refill"
    );
    assert_eq!(
        facade::free_batch(&[victim]).freed,
        0,
        "batch duplicate after refill"
    );
    assert_eq!(
        facade::free_range(victim.0, PAGE),
        0,
        "range duplicate after refill"
    );
    // Allocate every local frame and ensure no frame is handed out twice. The victim remains
    // owned by exactly one free inventory, so it may appear at most once; live drain frames must
    // not appear at all.
    let live: BTreeSet<u64> = drain.iter().map(|frame| frame.0).collect();
    let mut seen = BTreeSet::new();
    let next = alloc_frames(64);
    for frame in &next {
        assert!(
            !live.contains(&frame.0),
            "live frame {:#x} handed out again",
            frame.0
        );
        assert!(seen.insert(frame.0), "duplicate allocation {:#x}", frame.0);
    }
    free_all(&drain);
    free_all(&next);
}

#[test]
fn default_and_foreign_tokens_are_rejected_without_consuming_original() {
    let _guard = lock();
    let (frame, token) = facade::alloc_zeroed_table_frame().expect("construction frame");
    let default = facade::TableToken::default();
    assert!(
        !facade::mark_table_live(frame, default),
        "default token cannot publish"
    );
    let default = facade::TableToken::default();
    match facade::admit_table_frame(frame, default) {
        Err((failed, returned)) if failed == frame => {
            assert_eq!(returned, facade::TableToken::default());
        }
        _ => panic!("default token admitted"),
    }
    let default = facade::TableToken::default();
    match facade::free_unlinked_table_frame(frame, default) {
        Err((facade::FreeError::TableOwned, returned)) => {
            assert_eq!(returned, facade::TableToken::default());
        }
        _ => panic!("default token unwound a construction frame"),
    }
    facade::free_unlinked_table_frame(frame, token).expect("valid construction unwind");
    assert!(!facade::is_table_frame(frame));
}

#[test]
fn loader_reclaim_does_not_release_allocated_frames() {
    let _guard = lock();
    let frame = facade::alloc_frame().expect("allocated frame");
    assert_eq!(
        facade::reclaim_reserved_range(frame.0, PAGE),
        0,
        "reserved-only loader reclaim must not release an allocated frame"
    );
    // The allocated frame is still valid and can be returned normally.
    facade::free_frame(frame).expect("normal free");
    assert_eq!(
        facade::free_frame(frame),
        Err(facade::FreeError::DoubleFree)
    );
}

#[test]
fn concurrent_single_batch_and_range_returns_admit_only_one_owner() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let _guard = lock();
    let frame = facade::alloc_frame().expect("frame");
    let barrier = Arc::new(Barrier::new(9));
    let mut handles = Vec::new();
    for index in 0..8usize {
        let barrier = Arc::clone(&barrier);
        let physical = frame;
        handles.push(thread::spawn(move || {
            barrier.wait();
            match index % 3 {
                0 => usize::from(facade::free_frame(physical).is_ok()),
                1 => facade::free_batch(&[physical]).freed,
                _ => usize::try_from(facade::free_range(physical.0, PAGE)).unwrap_or(usize::MAX),
            }
        }));
    }
    barrier.wait();
    let mut accepted = 0usize;
    for handle in handles {
        accepted = accepted.saturating_add(handle.join().expect("race thread"));
    }
    assert_eq!(accepted, 1, "exactly one return path must own the frame");
    let next = alloc_frames(64);
    let mut seen = BTreeSet::new();
    for allocation in &next {
        assert!(
            seen.insert(allocation.0),
            "duplicate allocation {:#x} after concurrent returns",
            allocation.0
        );
    }
    free_all(&next);
}
