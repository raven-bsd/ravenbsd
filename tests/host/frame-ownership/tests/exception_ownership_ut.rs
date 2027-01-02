// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host regressions for KM01-AR-07 allocator rejection identities and dispositions.

use raven_frame_ownership::facade::{self, FrameRejectionKind, KernelPhysAddr as PhysAddr};
use std::alloc::{Layout, alloc_zeroed};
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
        facade::set_percpu_enabled(false);
        facade::init(arena as u64, 0, ARENA_BYTES as u64).expect("frame allocator init");
    });
    guard
}

fn allocation_guard() -> impl Drop {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            facade::test_disarm_release_rejection();
            facade::test_disarm_unlinked_release_rejection();
            facade::test_disarm_release_allocator_rejection();
            facade::test_disarm_unlinked_allocator_rejection();
        }
    }
    Guard
}

fn detached_table() -> PhysAddr {
    let (frame, token) = facade::alloc_zeroed_table_frame().expect("table frame");
    assert!(facade::mark_table_live(frame, token));
    let authority = facade::test_removal_detach_authority();
    let detach = facade::mark_table_detached_for_removal(&authority, frame).expect("detach");
    let _ = detach;
    frame
}

fn live_table() -> PhysAddr {
    let (frame, token) = facade::alloc_zeroed_table_frame().expect("table frame");
    assert!(facade::mark_table_live(frame, token));
    frame
}

#[test]
fn unlinked_release_rejection_returns_a_construction_token_and_retains_state() {
    let _guard = lock();
    let _cleanup = allocation_guard();
    let (frame, token) = facade::alloc_zeroed_table_frame().expect("table frame");
    facade::test_arm_unlinked_release_rejection(1);
    let returned = match facade::free_unlinked_table_frame(frame, token) {
        Err((_error, returned)) => returned,
        Ok(()) => panic!("injected unlinked release rejection was ignored"),
    };
    assert!(facade::is_table_frame(frame));
    assert_eq!(
        facade::free_frame(frame),
        Err(facade::FreeError::TableOwned)
    );
    facade::test_disarm_unlinked_release_rejection();
    facade::free_unlinked_table_frame(frame, returned).expect("retry keeps construction ownership");
    assert!(!facade::is_table_frame(frame));
}

#[test]
fn quarantine_table_frame_transitions_every_table_state_once() {
    let _guard = lock();
    let (construction, _construction_token) =
        facade::alloc_zeroed_table_frame().expect("construction table");
    let (admitted, admitted_token) = facade::alloc_zeroed_table_frame().expect("admitted table");
    let admitted_token = facade::admit_table_frame(admitted, admitted_token).expect("admit");
    let live = live_table();
    let detached = detached_table();
    let frames = [construction, admitted, live, detached];
    for frame in frames {
        assert!(
            facade::quarantine_table_frame(frame),
            "quarantine {frame:?}"
        );
        assert!(facade::is_table_frame(frame));
        assert_eq!(
            facade::free_frame(frame),
            Err(facade::FreeError::TableOwned)
        );
        let authority = facade::release_authority();
        let (freed, rejected) = facade::release_table_frames(&authority, &[frame]);
        assert_eq!(freed, 0, "quarantined frame must not be released");
        assert_eq!(rejected.as_slice(), &[frame]);
        assert_eq!(
            rejected.kind(0),
            Some(FrameRejectionKind::NotDetached),
            "a quarantined frame is not a detached release candidate"
        );
        assert_eq!(rejected.retained_len(), 0);
    }
    let _ = admitted_token;
}

#[test]
fn release_batch_reports_exact_retained_and_not_detached_identities() {
    let _guard = lock();
    let _cleanup = allocation_guard();
    let tables: Vec<PhysAddr> = (0..4).map(|_| detached_table()).collect();
    let authority = facade::release_authority();
    facade::test_arm_release_rejection(1);
    let (freed, rejected) = facade::release_table_frames(&authority, &tables);
    assert_eq!(freed, 3);
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected.as_slice(), &tables[..1]);
    assert_eq!(rejected.kind(0), Some(FrameRejectionKind::RetainedInjected));
    assert_eq!(rejected.retained_len(), 1);
    assert_eq!(rejected.not_retained_len(), 0);
    assert!(facade::is_table_frame(tables[0]));
    assert_eq!(
        facade::free_frame(tables[0]),
        Err(facade::FreeError::TableOwned)
    );
    for frame in &tables[1..] {
        assert!(!facade::is_table_frame(*frame));
    }
    facade::test_disarm_release_rejection();

    let live = live_table();
    let invalid = facade::phys(1);
    let mixed = [invalid, live];
    let (freed, rejected) = facade::release_table_frames(&authority, &mixed);
    assert_eq!(freed, 0);
    assert_eq!(rejected.len(), 2);
    assert_eq!(rejected.as_slice(), &mixed);
    assert_eq!(
        rejected.kind(0),
        Some(FrameRejectionKind::NotDetached),
        "invalid frame identity must be recorded without claiming retention"
    );
    assert_eq!(rejected.kind(1), Some(FrameRejectionKind::NotDetached));
    assert_eq!(rejected.retained_len(), 0);
    assert_eq!(rejected.not_retained_len(), 2);
    assert!(facade::is_table_frame(live));
}

#[test]
fn duplicate_detached_rejection_is_terminal_and_cannot_release_later() {
    let _guard = lock();
    let _cleanup = allocation_guard();
    let table = detached_table();
    let authority = facade::release_authority();
    facade::test_arm_release_rejection(1);
    let (freed, rejected) = facade::release_table_frames(&authority, &[table, table]);
    facade::test_disarm_release_rejection();
    assert_eq!(freed, 0, "a rejected duplicate must not release the frame");
    assert_eq!(rejected.len(), 2);
    assert_eq!(rejected.as_slice(), &[table, table]);
    assert_eq!(
        rejected.retained_len(),
        1,
        "only the validated synthetic refusal retains ownership"
    );
    assert_eq!(rejected.not_retained_len(), 1);
    assert!(
        facade::is_table_frame(table),
        "the rejected frame must remain table-owned and terminal"
    );
    let (freed_again, rejected_again) = facade::release_table_frames(&authority, &[table]);
    assert_eq!(freed_again, 0);
    assert_eq!(rejected_again.retained_len(), 0);
    assert_eq!(
        facade::free_frame(table),
        Err(facade::FreeError::TableOwned)
    );
}

#[test]
fn ordinary_free_batch_table_owned_refusals_do_not_claim_retained_ownership() {
    let _guard = lock();
    let table = live_table();
    let result = facade::free_batch(&[table, table]);
    assert_eq!(result.freed, 0);
    assert_eq!(result.rejected.len(), 2);
    assert_eq!(result.rejected.as_slice(), &[table, table]);
    assert_eq!(
        result.rejected.retained_len(),
        0,
        "table-owned refusal must not claim ordinary-frame retention"
    );
    assert_eq!(result.rejected.not_retained_len(), 2);
    assert!(facade::is_table_frame(table));

    // The original table owner still owns the frame and can detach/release it normally.
    let authority = facade::test_removal_detach_authority();
    let detach = facade::mark_table_detached_for_removal(&authority, table).expect("detach");
    let _ = detach;
    let release = facade::release_authority();
    let (freed, rejected) = facade::release_table_frames(&release, &[table]);
    assert_eq!(freed, 1);
    assert!(rejected.is_empty());
}

#[test]
fn unlinked_rejection_reports_fault_injection_separately_from_allocator_error() {
    let _guard = lock();
    let _cleanup = allocation_guard();
    let (frame, token) = facade::alloc_zeroed_table_frame().expect("table frame");
    facade::test_arm_unlinked_release_rejection(1);
    let returned = match facade::free_unlinked_table_frame(frame, token) {
        Err((facade::FreeError::FaultInjection, returned)) => returned,
        Err((error, _returned)) => panic!("synthetic refusal reported as {error:?}"),
        Ok(()) => panic!("injected unlinked release rejection was ignored"),
    };
    facade::test_disarm_unlinked_release_rejection();
    facade::free_unlinked_table_frame(frame, returned).expect("retry after synthetic refusal");
    assert!(!facade::is_table_frame(frame));
}

#[test]
fn ordinary_free_batch_returns_every_rejected_identity_and_reason() {
    let _guard = lock();
    let _cleanup = allocation_guard();
    let first = facade::alloc_frame().expect("ordinary frame");
    let table = live_table();
    let second = facade::alloc_frame().expect("ordinary frame");
    let invalid = facade::phys(1);
    let result = facade::free_batch(&[first, table, invalid, first]);
    assert_eq!(result.freed, 1);
    assert_eq!(result.rejected.len(), 3);
    assert_eq!(
        result.rejected.as_slice(),
        &[table, invalid, first],
        "rejection order must preserve exact input identities"
    );
    assert_eq!(
        result.rejected.kind(0),
        Some(FrameRejectionKind::TableOwned),
        "table-owned refusal must not claim ordinary ownership"
    );
    assert_eq!(
        result.rejected.kind(1),
        Some(FrameRejectionKind::NotAllocated(
            facade::FreeError::OutOfRange
        ))
    );
    assert_eq!(
        result.rejected.kind(2),
        Some(FrameRejectionKind::Duplicate),
        "the repeated identity is recorded as duplicate without a second free"
    );
    assert_eq!(result.rejected.retained_len(), 0);
    assert_eq!(result.rejected.not_retained_len(), 3);
    assert!(facade::is_table_frame(table));
    facade::free_frame(second).expect("unrelated live frame");
}

#[test]
fn allocator_rejection_reasons_are_preserved_for_table_and_construction_paths() {
    let _guard = lock();
    let _cleanup = allocation_guard();
    // Detached table release: allocator reports DoubleFree after state validation. The frame is
    // terminal but recorded as not allocated rather than synthetically retained.
    let table = detached_table();
    let authority = facade::release_authority();
    facade::test_arm_release_allocator_rejection(facade::FreeError::DoubleFree);
    let (freed, rejected) = facade::release_table_frames(&authority, &[table]);
    assert_eq!(freed, 0);
    assert_eq!(rejected.len(), 1);
    assert_eq!(
        rejected.kind(0),
        Some(FrameRejectionKind::NotAllocated(
            facade::FreeError::DoubleFree
        ))
    );
    assert_eq!(rejected.retained_len(), 0);
    assert!(facade::is_table_frame(table));
    let (again, rejected_again) = facade::release_table_frames(&authority, &[table]);
    assert_eq!(again, 0);
    assert_eq!(rejected_again.retained_len(), 0);

    // Construction unwind: synthetic refusal is FaultInjection, allocator refusal preserves its
    // actual FreeError and valid construction token.
    let (frame, token) = facade::alloc_zeroed_table_frame().expect("construction table");
    facade::test_arm_unlinked_release_rejection(1);
    let token = match facade::free_unlinked_table_frame(frame, token) {
        Err((facade::FreeError::FaultInjection, returned)) => returned,
        _ => panic!("synthetic construction refusal lost reason"),
    };
    facade::test_arm_unlinked_allocator_rejection(facade::FreeError::DoubleFree);
    let token = match facade::free_unlinked_table_frame(frame, token) {
        Err((facade::FreeError::DoubleFree, returned)) => returned,
        _ => panic!("allocator construction refusal lost reason"),
    };
    facade::free_unlinked_table_frame(frame, token).expect("clean retry after disarmed faults");
    assert!(!facade::is_table_frame(frame));
}
