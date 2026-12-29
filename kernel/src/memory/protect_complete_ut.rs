// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the TLB completion, revocation and ASID ownership contract.
//!
//! The failure policy is architecture-neutral: a target that never acknowledges must produce a
//! terminal failure, an unconfirmed revocation must not return its frames to the allocator, and
//! an ASID must be owned by one address-space root for the lifetime of its generation. The
//! aarch64 and x86-64 callers apply these decisions, so the tests exercise the same code.

use super::*;

#[test]
fn protect_reports_a_failed_completion() {
    assert_eq!(protect_result(false), Err(Errno::EAGAIN));
}

#[test]
fn protect_reports_success_only_on_completion() {
    assert_eq!(protect_result(true), Ok(()));
}

#[test]
fn unmap_with_unconfirmed_revocation_is_not_success() {
    assert_eq!(unmap_result(false), Err(Errno::EAGAIN));
}

#[test]
fn unmap_with_confirmed_revocation_succeeds() {
    assert_eq!(unmap_result(true), Ok(()));
}

#[test]
fn unconfirmed_revocation_quarantines_the_frames() {
    assert_eq!(unmap_disposition(false), FrameDisposition::Quarantine);
}

#[test]
fn confirmed_revocation_releases_the_frames() {
    assert_eq!(unmap_disposition(true), FrameDisposition::Release);
}

fn retirement_request(
    root: u64,
    incarnation: u64,
    scope: RetirementScope,
    operation: u64,
    after_sequence: u64,
) -> RetirementRequest {
    RetirementRequest::new(
        RootIdentity::new(root, incarnation),
        scope,
        operation,
        after_sequence,
    )
}

#[test]
fn matching_success_completion_releases_once_and_rejects_repeated_release() {
    let request = retirement_request(
        0x1000_0000,
        7,
        RetirementScope::range(0x4000, 4096),
        11,
        current_completion_sequence(),
    );
    let mut state = RetirementState::new(request, true);
    let completion = TlbCompletion::from_flush(request, true);
    assert_eq!(state.complete(completion), Ok(FrameDisposition::Release));
    assert!(state.is_resolved());
    assert_eq!(
        state.complete(completion),
        Err(CompletionError::AlreadyResolved)
    );
}

#[test]
fn matching_failed_completion_quarantines_once() {
    let request = retirement_request(
        0x1000_0000,
        7,
        RetirementScope::range(0x4000, 4096),
        12,
        current_completion_sequence(),
    );
    let mut state = RetirementState::new(request, true);
    let completion = TlbCompletion::from_flush(request, false);
    assert_eq!(state.complete(completion), Ok(FrameDisposition::Quarantine));
    assert!(state.is_resolved());
    assert_eq!(
        state.complete(completion),
        Err(CompletionError::AlreadyResolved)
    );
}

#[test]
fn completion_rejects_wrong_root_and_keeps_pending() {
    let scope = RetirementScope::range(0x4000, 4096);
    let request = retirement_request(0x1000_0000, 7, scope, 13, current_completion_sequence());
    let mut state = RetirementState::new(request, true);
    let wrong = retirement_request(0x2000_0000, 7, scope, 13, current_completion_sequence());
    assert_eq!(
        state.complete(TlbCompletion::from_flush(wrong, true)),
        Err(CompletionError::WrongRoot)
    );
    assert!(!state.is_resolved());
    assert_eq!(
        state.complete(TlbCompletion::from_flush(request, true)),
        Ok(FrameDisposition::Release)
    );
}

#[test]
fn completion_rejects_wrong_range() {
    let request = retirement_request(
        0x1000_0000,
        7,
        RetirementScope::range(0x4000, 4096),
        14,
        current_completion_sequence(),
    );
    let mut state = RetirementState::new(request, true);
    let wrong = retirement_request(
        0x1000_0000,
        7,
        RetirementScope::range(0x4000, 8192),
        14,
        current_completion_sequence(),
    );
    assert_eq!(
        state.complete(TlbCompletion::from_flush(wrong, true)),
        Err(CompletionError::WrongScope)
    );
    assert!(!state.is_resolved());
}

#[test]
fn completion_rejects_earlier_root_generation() {
    let scope = RetirementScope::range(0x4000, 4096);
    let request = retirement_request(0x1000_0000, 8, scope, 15, current_completion_sequence());
    let mut state = RetirementState::new(request, true);
    let earlier = retirement_request(0x1000_0000, 7, scope, 15, current_completion_sequence());
    assert_eq!(
        state.complete(TlbCompletion::from_flush(earlier, true)),
        Err(CompletionError::WrongGeneration)
    );
    assert!(!state.is_resolved());
}

#[test]
fn completion_rejects_completion_from_an_earlier_sequence() {
    let scope = RetirementScope::range(0x4000, 4096);
    let token_request = retirement_request(0x1000_0000, 7, scope, 16, 0);
    let stale = TlbCompletion::from_flush(token_request, true);
    let request = retirement_request(0x1000_0000, 7, scope, 16, current_completion_sequence());
    let mut state = RetirementState::new(request, true);
    assert_eq!(state.complete(stale), Err(CompletionError::StaleCompletion));
    assert!(!state.is_resolved());
}

#[test]
fn completion_rejects_empty_range_for_a_nonempty_retirement() {
    let request = retirement_request(
        0x1000_0000,
        7,
        RetirementScope::range(0x4000, 4096),
        17,
        current_completion_sequence(),
    );
    let mut state = RetirementState::new(request, true);
    let empty = retirement_request(0x1000_0000, 7, RetirementScope::range(0x4000, 0), 17, 0);
    assert_eq!(
        state.complete(TlbCompletion::from_flush(empty, true)),
        Err(CompletionError::EmptyRange)
    );
    assert!(!state.is_resolved());
}

#[test]
fn completion_rejects_a_different_operation() {
    let scope = RetirementScope::range(0x4000, 4096);
    let request = retirement_request(0x1000_0000, 7, scope, 18, current_completion_sequence());
    let mut state = RetirementState::new(request, true);
    let other = retirement_request(0x1000_0000, 7, scope, 19, current_completion_sequence());
    assert_eq!(
        state.complete(TlbCompletion::from_flush(other, true)),
        Err(CompletionError::WrongOperation)
    );
    assert!(!state.is_resolved());
}

#[test]
fn whole_root_completion_is_distinct_from_range_completion() {
    let request = retirement_request(
        0x1000_0000,
        7,
        RetirementScope::whole_root(),
        20,
        current_completion_sequence(),
    );
    let mut state = RetirementState::new(request, true);
    let range = retirement_request(0x1000_0000, 7, RetirementScope::range(0x4000, 4096), 20, 0);
    assert_eq!(
        state.complete(TlbCompletion::from_flush(range, true)),
        Err(CompletionError::WrongScope)
    );
    assert!(!state.is_resolved());
    assert_eq!(
        state.complete(TlbCompletion::from_whole_root_retirement(request)),
        Ok(FrameDisposition::Release)
    );
}

#[test]
fn abandoned_pending_retirement_is_accounted_and_cannot_release_later() {
    let request = retirement_request(
        0x1000_0000,
        7,
        RetirementScope::range(0x4000, 4096),
        21,
        current_completion_sequence(),
    );
    let mut state = RetirementState::new(request, true);
    assert_eq!(state.abandon(), Some(FrameDisposition::Quarantine));
    assert!(state.is_resolved());
    assert_eq!(state.abandon(), None);
    assert_eq!(
        state.complete(TlbCompletion::from_flush(request, true)),
        Err(CompletionError::AlreadyResolved)
    );
}

#[test]
fn boolean_only_table_completion_api_is_removed() {
    let table_retire = include_str!("table_retire.rs");
    let protect_complete = include_str!("protect_complete.rs");
    assert!(!table_retire.contains("fn complete_tables("));
    assert!(!table_retire.contains("fn confirm(completed: bool"));
    assert!(table_retire.contains("struct PendingTableRetirement"));
    assert!(table_retire.contains("struct RootReleasePermit"));
    assert!(!protect_complete.contains("fn table_retirement_disposition(completed: bool)"));
}

#[test]
fn an_unreferenced_root_can_be_unwound_and_a_referenced_root_is_retained() {
    assert_eq!(
        root_retirement_disposition(false),
        FrameDisposition::Release
    );
    assert_eq!(
        root_retirement_disposition(true),
        FrameDisposition::Quarantine
    );
}

#[test]
fn ack_wait_fails_terminally_after_the_release_bound() {
    let wait = TlbWait::new(1_000, 100, 1_000);
    assert!(!wait.released(1_999));
    assert!(wait.released(2_000));
    assert!(wait.released(2_001));
}

#[test]
fn ack_wait_reports_the_diagnostic_before_the_release_bound() {
    let wait = TlbWait::new(1_000, 100, 1_000);
    assert!(!wait.past_diagnostic(1_099));
    assert!(wait.past_diagnostic(1_100));
    assert!(!wait.released(1_100));
}

#[test]
fn ack_wait_bound_does_not_overflow() {
    // The elapsed time saturates instead of wrapping, so a deadline near `u64::MAX` still
    // releases once the bound has passed.
    let wait = TlbWait::new(u64::MAX - 10, 3, 5);
    assert!(wait.past_diagnostic(u64::MAX));
    assert!(wait.released(u64::MAX));
}

#[test]
fn shootdown_targets_only_the_changed_root() {
    assert!(targets_cpu(true, 0x1000, 0x1000, false));
    assert!(!targets_cpu(true, 0x1000, 0x2000, false));
}

#[test]
fn shootdown_never_targets_the_shooter() {
    assert!(!targets_cpu(true, 0x1000, 0x1000, true));
    assert!(!targets_cpu(false, 0x1000, 0x2000, true));
}

#[test]
fn shootdown_targets_every_cpu_when_the_root_is_unknown() {
    assert!(targets_cpu(false, 0x1000, 0x2000, false));
}

#[test]
fn asid_distinct_roots_never_share_an_asid() {
    let mut table = AsidTable::new();
    // Same low byte, different roots: the PID-derived scheme collides here.
    let first = table.assign(0x1000, &[]);
    let second = table.assign(0x1100, &[]);
    assert_ne!(first.lease.asid, second.lease.asid);
}

#[test]
fn asid_is_stable_for_the_same_root_on_another_cpu() {
    let mut table = AsidTable::new();
    let first = table.assign(0x4000, &[]);
    let migrated = table.assign(0x4000, &[first.lease.asid]);
    assert_eq!(first.lease, migrated.lease);
}

#[test]
fn asid_kernel_root_is_zero() {
    let mut table = AsidTable::new();
    let lease = table.assign(0, &[]);
    assert_eq!(lease.lease.asid, 0);
}

#[test]
fn retired_root_lease_is_not_inherited_by_reused_root_pa() {
    let mut table = AsidTable::new();
    let old = table.assign(0x1000_0000, &[]);
    assert_eq!(table.lease_of(0x1000_0000), Some(old.lease));
    let seen = core::cell::Cell::new(None);
    let retired = table.retire_root_with_invalidation(0x1000_0000, |lease| {
        seen.set(lease);
    });
    assert_eq!(retired, Some(old.lease));
    assert_eq!(seen.get(), Some(old.lease));
    assert_eq!(table.lease_of(0x1000_0000), None);
    let fresh = table.assign(0x1000_0000, &[]);
    assert_ne!(fresh.lease.asid, 0);
    assert_ne!(
        fresh.lease.asid, old.lease.asid,
        "reused root PA must receive a fresh lease"
    );
    assert_eq!(table.lease_of(0x1000_0000), Some(fresh.lease));
}

#[test]
fn retiring_a_root_still_completes_invalidation_when_no_lease_was_installed() {
    let mut table = AsidTable::new();
    let calls = core::cell::Cell::new(0u32);
    let retired = table.retire_root_with_invalidation(0x2000_0000, |lease| {
        assert_eq!(lease, None);
        calls.set(calls.get() + 1);
    });
    assert_eq!(retired, None);
    assert_eq!(calls.get(), 1);
    assert_eq!(table.lease_of(0x2000_0000), None);
}

#[test]
fn retired_root_lease_is_reclaimed_by_rollover_without_being_retained_active() {
    let mut table = AsidTable::new();
    let active = table.assign(0x10_0000, &[]);
    let retired_root = 0x20_0000;
    let retired = table.assign(retired_root, &[]);
    assert_eq!(table.retire_root(retired_root), Some(retired.lease));
    assert_eq!(table.lease_of(retired_root), None);
    let active_asids = [active.lease.asid];
    let mut rolled = None;
    for index in 0..=ASID_COUNT {
        let assignment = table.assign(0x1000_0000 + index as u64 * 0x1000, &active_asids);
        if assignment.rolled {
            rolled = Some(assignment);
            break;
        }
    }
    let rolled = rolled.expect("no rollover when the ASID space is full");
    let retained = table.assign(0x10_0000, &active_asids);
    assert_eq!(retained.lease.asid, active.lease.asid);
    assert_eq!(retained.lease.generation, rolled.lease.generation);
    assert_eq!(table.lease_of(retired_root), None);
}

#[test]
fn asid_rollover_retains_active_and_reclaims_inactive() {
    let mut table = AsidTable::new();
    let active = table.assign(0x10_0000, &[]);
    let inactive = table.assign(0x20_0000, &[]);
    let active_asids = [active.lease.asid];
    // Exhaust the free ASIDs, always reporting the active root, so the rollover must retain it.
    let mut rolled = None;
    for index in 0..=ASID_COUNT {
        let assignment = table.assign(0x1000_0000 + index as u64 * 0x1000, &active_asids);
        if assignment.rolled {
            rolled = Some(assignment);
            break;
        }
    }
    let rolled = rolled.expect("no rollover when the ASID space is full");
    assert_ne!(rolled.lease.generation, active.lease.generation);
    // The active root keeps its ASID in the new generation.
    let retained = table.assign(0x10_0000, &active_asids);
    assert_eq!(retained.lease.asid, active.lease.asid);
    assert_eq!(retained.lease.generation, rolled.lease.generation);
    // The inactive root's ASID was reclaimed and is handed to a fresh root.
    let mut reclaimed = false;
    for index in 0..ASID_COUNT {
        let fresh = table.assign(0x2000_0000 + index as u64 * 0x1000, &active_asids);
        assert_ne!(fresh.lease.asid, active.lease.asid);
        if fresh.lease.asid == inactive.lease.asid {
            reclaimed = true;
            break;
        }
    }
    assert!(
        reclaimed,
        "an inactive ASID was never reclaimed after rollover"
    );
}
