// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for frame-identity pin/share state and batched pin transitions.

use super::*;
use raven_rmm::PhysAddr as PagePhysAddr;

/// A frame range far above the allocator's 512 MiB managed cap, so a deferred free attempt is
/// rejected by the buddy instead of touching a live allocation.
const TEST_BASE: u64 = 0x4000_0000;

/// Serialises the tests that share the process-wide hold table.
static TEST_LOCK: crate::log::SpinMutex<()> = crate::log::SpinMutex::new(());

fn test_frame(index: u64) -> PagePhysAddr {
    PagePhysAddr(TEST_BASE.saturating_add(index.saturating_mul(PAGE_SIZE)))
}

#[test]
fn distinct_pins_use_one_lock_and_no_key_comparisons() {
    let _guard = TEST_LOCK.lock();
    test_reset_holds(TEST_BASE / PAGE_SIZE, 1024);
    let mut frames: alloc::vec::Vec<PagePhysAddr> = (0..256).map(test_frame).collect();
    let batch = pin_frames(&frames).expect("pin batch");
    assert_eq!(batch.holds, 256);
    assert_eq!(batch.releases, 0);
    assert_eq!(batch.lookups, 256);
    assert_eq!(batch.compares, 0);
    assert_eq!(batch.locks, 1);
    assert_eq!(batch.freed, 0);

    let unpin = unpin_frames(&mut frames);
    assert_eq!(unpin.holds, 0);
    assert_eq!(unpin.releases, 256);
    assert_eq!(unpin.lookups, 256);
    assert_eq!(unpin.compares, 0);
    assert_eq!(unpin.locks, 1);
    assert_eq!(unpin.freed, 0);

    for index in 0..256 {
        assert_eq!(test_pin_state(TEST_BASE + index * PAGE_SIZE), (0, false));
    }
}

#[test]
fn repeated_pin_keeps_the_deferred_free_until_the_last_unpin() {
    let _guard = TEST_LOCK.lock();
    test_reset_holds(TEST_BASE / PAGE_SIZE, 16);
    let frame = test_frame(0);
    let batch = pin_frames(&[frame, frame]).expect("two pins");
    assert_eq!(batch.holds, 2);
    assert!(defer_pinned_free(frame.0));
    assert_eq!(test_pin_state(frame.0), (2, true));

    let first = unpin_frames(&mut [frame]);
    assert_eq!(first.releases, 1);
    assert_eq!(test_pin_state(frame.0), (1, true));

    let last = unpin_frames(&mut [frame]);
    assert_eq!(last.releases, 1);
    assert_eq!(test_pin_state(frame.0), (0, false));
    assert!(!defer_pinned_free(frame.0));
}

#[test]
fn deferred_free_compacts_only_final_aliases() {
    let _guard = TEST_LOCK.lock();
    test_reset_holds(TEST_BASE / PAGE_SIZE, 16);
    let [a, b, c] = [test_frame(1), test_frame(2), test_frame(3)];
    let mut frames = [a, b, c, b, a];
    pin_frames(&frames).unwrap();
    assert!(defer_pinned_free(b.0));
    assert!(defer_pinned_free(c.0));
    let batch = unpin_frames(&mut frames);
    assert_eq!(batch.releases, 5);
    assert_eq!(frames.get(..2), Some([c, b].as_slice()));
    for frame in [a, b, c] {
        assert_eq!(test_pin_state(frame.0), (0, false));
    }
}

#[test]
fn share_count_preserves_the_last_owner() {
    let _guard = TEST_LOCK.lock();
    test_reset_holds(TEST_BASE / PAGE_SIZE, 16);
    let frame = PhysAddr(test_frame(3).0);
    assert!(!is_shared(frame));
    assert!(share_frame(frame));
    assert_eq!(test_share_count(frame.0), 2);
    assert!(is_shared(frame));
    assert!(share_frame(frame));
    assert_eq!(test_share_count(frame.0), 3);
    release_shared(frame);
    assert_eq!(test_share_count(frame.0), 2);
    assert!(is_shared(frame));
    release_shared(frame);
    assert_eq!(test_share_count(frame.0), 0);
    assert!(!is_shared(frame));
    release_shared(frame);
    assert_eq!(test_share_count(frame.0), 0);
}

#[test]
fn pin_and_share_state_are_independent_at_frame_identity() {
    let _guard = TEST_LOCK.lock();
    test_reset_holds(TEST_BASE / PAGE_SIZE, 16);
    let page = test_frame(7);
    let frame = PhysAddr(page.0);
    assert!(share_frame(frame));
    assert!(pin_frames(&[page]).is_some());
    assert!(is_shared(frame));
    assert!(defer_pinned_free(frame.0));
    let batch = unpin_frames(&mut [page]);
    assert_eq!(batch.releases, 1);
    assert!(is_shared(frame));
    release_shared(frame);
    assert!(!is_shared(frame));
}

#[test]
fn frames_outside_the_managed_range_are_rejected() {
    let _guard = TEST_LOCK.lock();
    test_reset_holds(TEST_BASE / PAGE_SIZE, 16);
    let inside = test_frame(15);
    let outside = test_frame(16);
    assert!(pin_frames(&[inside]).is_some());
    assert!(pin_frames(&[outside]).is_none());
    assert_eq!(test_pin_state(outside.0), (0, false));
    let outside = PhysAddr(outside.0);
    assert!(!share_frame(outside));
    assert!(!is_shared(outside));
    release_shared(outside);
    assert!(!defer_pinned_free(outside.0));
}

#[test]
fn pin_count_boundary_refuses_without_freeing_outstanding_pins() {
    let _guard = TEST_LOCK.lock();
    test_reset_holds(TEST_BASE / PAGE_SIZE, 16);
    let frame = test_frame(11);
    let limit = u64::from(PIN_COUNT_MASK);

    let mut pinned = 0u64;
    while pinned < limit.saturating_sub(1) {
        assert!(pin_frames(&[frame]).is_some());
        pinned = pinned.saturating_add(1);
    }
    assert_eq!(test_pin_state(frame.0), (PIN_COUNT_MASK - 1, false));

    // A duplicate frame that would overflow the count is refused and the first increment is
    // rolled back.
    assert!(pin_frames(&[frame, frame]).is_none());
    assert_eq!(test_pin_state(frame.0), (PIN_COUNT_MASK - 1, false));

    assert!(pin_frames(&[frame]).is_some());
    assert_eq!(test_pin_state(frame.0), (PIN_COUNT_MASK, false));

    // The next pin is refused instead of saturating the count.
    assert!(pin_frames(&[frame]).is_none());
    assert_eq!(test_pin_state(frame.0), (PIN_COUNT_MASK, false));

    // The frame stays pinned until the last outstanding pin is released.
    let mut released = 0u64;
    while released < limit {
        let batch = unpin_frames(&mut [frame]);
        assert_eq!(batch.releases, 1);
        released = released.saturating_add(1);
        if released < limit {
            let expected = u16::try_from(limit - released).expect("count fits the mask");
            assert_eq!(test_pin_state(frame.0), (expected, false));
        }
    }
    assert_eq!(test_pin_state(frame.0), (0, false));
}
