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

#[test]
fn completion_receipt_constructors_and_boolean_table_release_are_removed() {
    let table_retire = include_str!("table_retire.rs");
    let table_reader = include_str!("table_reader.rs");
    let protect_complete = include_str!("protect_complete.rs");
    let x86_shootdown = include_str!("../smp/shootdown.rs");
    let arm_shootdown = include_str!("../sched/smp_shim.rs");
    let aspace = include_str!("aspace.rs");
    let paging = include_str!("paging.rs");
    let frame = include_str!("frame.rs");
    for removed in [
        "TlbCompletion::from_flush",
        "from_whole_root_retirement",
        "flush_range_for_root_request",
        "struct TlbCompletion",
        "struct RetirementState",
        "struct RootReleasePermit",
        "struct AllocatorReleaseAuthority",
        "fn complete_tables(",
        "fn confirm(completed: bool",
        "ever_published",
        "mark_published",
        "as_slice(&self) -> &[PhysAddr]",
        "pub const fn get(",
    ] {
        assert!(
            !table_retire.contains(removed),
            "table_retire still exposes {removed}"
        );
        assert!(
            !protect_complete.contains(removed),
            "protect_complete still exposes {removed}"
        );
        assert!(
            !x86_shootdown.contains(removed),
            "x86 shootdown still exposes {removed}"
        );
        assert!(
            !arm_shootdown.contains(removed),
            "aarch64 shootdown still exposes {removed}"
        );
    }
    // The production completion owner must itself call the architectural shootdown, seal the
    // removal before doing so, and drain A01 readers before any allocator release.
    assert!(table_retire.contains("pub(crate) fn complete(mut self) -> TableCompletion"));
    assert!(table_retire.contains("flush_range_for_root("));
    assert!(table_retire.contains("table_reader::quiesce_readers_with_context("));
    assert!(table_reader.contains("pub(crate) fn quiesce_readers()"));
    assert!(table_retire.contains("struct PendingTableRetirement"));
    assert!(table_retire.contains("struct TableReleaseAuthority"));
    assert!(table_retire.contains("checked_add(1)"));
    assert!(!table_retire.contains("NEXT_RETIREMENT_OPERATION.fetch_add"));
    assert!(table_retire.contains("pub(crate) struct TableReleaseAuthority {"));
    assert!(table_retire.contains("context: frame::RetirementTraceContext"));
    assert!(!table_retire.contains("pub(crate) fn new() -> Self"));
    assert!(table_retire.contains("ROOT_LIFECYCLE.begin_retirement("));
    assert!(table_retire.contains("root_inactive()"));
    assert!(table_retire.contains("finish_retirement(retirement)"));
    assert!(table_retire.contains("pub(crate) use crate::memory::aspace::RemovalOwner"));
    assert!(table_retire.contains("impl Drop for PendingTableRetirement"));
    assert!(table_retire.contains("impl Drop for ConfirmedTables"));
    assert!(table_retire.contains("impl Drop for QuarantinedTables"));
    assert!(!table_retire.contains("fn into_tables"));
    assert!(!table_retire.contains("pub(crate) fn new("));
    assert!(aspace.contains("pub(crate) fn seal(mut self) -> Option<PendingTableRetirement>"));
    assert!(aspace.contains("impl Drop for RemovalOwner"));
    assert!(!aspace.contains("tables_mut"));
    assert!(!table_retire.contains("tables_mut"));
    assert!(!aspace.contains("pub(crate) fn tables_mut"));
    assert!(
        aspace.contains("pub fn mapper(&mut self) -> Result<AddressSpaceMapper<'_>, MapError>")
    );
    assert!(aspace.contains("fn raw_mapper_with_identity"));
    assert!(aspace.contains("pub(crate) struct RootTeardown"));
    assert!(aspace.contains("impl Drop for AddressSpace"));
    assert!(aspace.contains("table_retire::retire_address_space(RootTeardown"));
    assert!(aspace.contains("ROOT_LIFECYCLE.lease_root(root.0, incarnation)?"));
    assert!(aspace.contains("ROOT_LIFECYCLE.validate_active_binding"));
    assert!(aspace.contains("pub(crate) struct SealedRemoval"));
    assert!(aspace.contains("pub(crate) struct RemovalOwner"));
    assert!(!paging.contains("pub fn free_user_tables"));
    assert!(!table_retire.contains("pub fn free_user_tables"));
    assert!(table_retire.contains("pub(crate) fn retire_address_space(teardown: RootTeardown)"));
    assert!(table_retire.contains("record_refused_root"));
    assert!(table_retire.contains("RootRetirementContext::new("));
    assert!(
        table_retire.contains("RootRetirementContext::new_with_operation(&retirement, operation)")
    );
    assert!(table_retire.contains("let validated = context.root();"));
    assert!(table_retire.contains("quarantine_rejected_tables"));
    assert!(table_retire.contains("rejected_tables"));
    assert!(table_retire.contains("quarantine_root_with_frames"));
    assert!(frame.contains("TABLE_RELEASING"));
    assert!(frame.contains("IrqSpinLock<Option<State>>"));
    assert!(frame.contains("IrqSpinLock<Option<HoldTable<'static>>>"));
    assert!(frame.contains("test_release_pause_point"));
    assert!(frame.contains("free_in_allocator"));
    assert!(!frame.contains("let mut mapper = match table_retire"));
    assert!(protect_complete.contains("pub struct TlbWait"));
    assert!(!protect_complete.contains("fn table_retirement_disposition(completed: bool)"));
    // The capture path gates frame release on removal AND completion, and failed captures move
    // their frames into the same quarantine ledger instead of dropping raw ownership.
    let capture = include_str!("../ipc/capture.rs");
    let uspace = include_str!("uspace.rs");
    assert!(capture.contains("outcome.releasable()"));
    assert!(capture.contains("self.frames.quarantine()"));
    assert!(capture.contains("owner.abandon()"));
    assert!(table_retire.contains("quarantine_capture_frames"));
    assert!(uspace.contains("impl Drop for UnmapDeferred"));
    assert!(uspace.contains("PendingTableRetirement::abandon"));
    // The helper remains a pure policy query; it does not construct or release an owner.
    assert!(protect_complete.contains("pub fn unmap_disposition"));
}

#[test]
fn activation_after_retirement_has_no_never_published_exemption() {
    let root_lifecycle = include_str!("root_lifecycle.rs");
    assert!(!root_lifecycle.contains("ever_published"));
    assert!(!root_lifecycle.contains("mark_published"));
    assert!(root_lifecycle.contains("state == ENTRY_STATE_RETIRING"));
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

#[test]
fn ownership_closure_invariants_are_enforced_in_production_sources() {
    let aspace = include_str!("aspace.rs");
    let paging = include_str!("paging.rs");
    let backend = include_str!("paging_backend.rs");
    let frame = include_str!("frame.rs");
    let table_retire = include_str!("table_retire.rs");
    let cache = include_str!("../../../crates/raven-frames/src/cache.rs");

    // Removal authority: only the address-space owner capability constructs the identity-bound
    // backend, and the ordinary backend components expose no construction literal.
    assert!(aspace.contains("pub(crate) struct OwnerMapperCapability"));
    assert!(aspace.contains("KernelMapperBackend::new(&OwnerMapperCapability::new())"));
    assert!(paging.contains("pub(crate) fn with_root_mapper"));
    assert!(backend.contains("pub(super) fn new_components"));
    assert!(backend.contains("pub(super) fn new_owner_components"));
    assert!(!backend.contains("pub struct KernelFrameAllocator;"));
    assert!(backend.contains("impl_kernel_frame_allocator!(KernelFrameAllocator, detach_none)"));
    assert!(backend.contains("impl_kernel_frame_allocator!(OwnerFrameAllocator, detach_owner)"));
    assert!(backend.contains("mark_table_detached_for_removal(&allocator.authority, frame)"));
    assert!(frame.contains("RetirementDetachAuthority"));
    assert!(frame.contains("RemovalDetachAuthority"));
    assert!(!frame.contains("pub(crate) fn mark_table_detached(frame: PhysAddr)"));
    assert!(paging.contains("context: &crate::memory::table_retire::RootRetirementContext"));
    assert!(paging.contains("context: &mut crate::memory::table_retire::RootRetirementContext"));
    assert!(!paging.contains("accept: &mut impl FnMut"));
    assert!(table_retire.contains("struct RootRetirementContext"));
    assert!(table_retire.contains("pub(crate) fn accept_detached"));

    // Construction authority: opaque tokens and strict phases replace PA-only reverse
    // transitions; published frames cannot return to construction.
    assert!(frame.contains("pub struct TableToken"));
    assert!(frame.contains("enum TableTokenPhase"));
    assert!(frame.contains("TABLE_ADMITTED"));
    assert!(!frame.contains("fn mark_table_unlinked"));
    assert!(frame.contains("pub(crate) fn admit_table_frame"));
    assert!(frame.contains("pub(crate) fn rollback_admitted_frame"));
    assert!(frame.contains("pub(crate) fn publish_admitted_frame"));
    assert!(frame.contains("pub(crate) fn free_unlinked_table_frame"));
    assert!(frame.contains("token.phase != TableTokenPhase::Construction"));
    assert!(frame.contains("token.phase != TableTokenPhase::Admitted"));
    assert!(frame.contains("token.phase != TableTokenPhase::Detached"));

    // Rejection/quarantine: fixed inline batch storage, quarantine after unlocking.
    assert!(frame.contains("pub(crate) const TABLE_RELEASE_BATCH: usize = 32"));
    assert!(frame.contains("pub struct RejectedTableBatch"));
    assert!(!frame.contains("PageList"));
    assert!(table_retire.contains("rejected_tables: frame::RejectedTableBatch"));
    assert!(!table_retire.contains("let mut rejected_frames = PageList::new()"));
    assert!(table_retire.contains("quarantine_rejected_tables(batch_rejected)"));

    // Duplicate release: every generic return checks cache and local magazine inventory; loader
    // reclaim is reserved-only.
    assert!(frame.contains("if self.cache.contains(frame) || contains_local(frame)"));
    assert!(frame.contains("fn reclaim_reserved_range"));
    assert!(paging.contains("frame::reclaim_reserved_range"));
    assert!(cache.contains("if self.contains(frame) {"));

    // Deterministic contention: the pause waits for an observed contended acquisition with a
    // bounded timeout rather than a fixed sleep.
    assert!(frame.contains("test_observe_release_contention"));
    assert!(frame.contains("TEST_RELEASE_CONTENTION_OBSERVED"));
    assert!(frame.contains("CONTENTION_TIMEOUT_NS"));
    assert!(!frame.contains("25_000_000"));
}
