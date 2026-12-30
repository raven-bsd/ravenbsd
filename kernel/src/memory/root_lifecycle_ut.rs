// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the root activation, incarnation and retirement lifetime protocol.
//!
//! The model mirrors the production activation intervals: an activation remains open between
//! `begin_activation` and `complete_activation`, during which both the outgoing and incoming
//! roots stay represented for retirement and shootdown snapshots. Registered incarnation tokens
//! bind every admission so stale requests cannot cross release and a recycled physical frame
//! receives a fresh incarnation rather than inheriting an old retirement marker.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as StdOrdering};
use std::thread;

use super::host_lock;
use super::*;

const ROOT_A: u64 = 0x0000_0000_0100_0000;
const ROOT_B: u64 = 0x0000_0000_0200_0000;
const ROOT_C: u64 = 0x0000_0000_0300_0000;
const ROOT_D: u64 = 0x0000_0000_0400_0000;

fn register(lifecycle: &RootLifecycle, root: u64) -> RootIncarnation {
    lifecycle.register_root(root).expect("root registration")
}

fn setup_ab() -> (RootLifecycle, RootIncarnation, RootIncarnation) {
    let lifecycle = RootLifecycle::new();
    let a = register(&lifecycle, ROOT_A);
    let b = register(&lifecycle, ROOT_B);
    assert!(lifecycle.initialize_current(0, ROOT_A, a));
    (lifecycle, a, b)
}

#[test]
fn initialized_current_root_and_incarnation_are_visible() {
    let lifecycle = RootLifecycle::new();
    let a = register(&lifecycle, ROOT_A);
    assert!(lifecycle.initialize_current(0, ROOT_A, a));
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert_eq!(lifecycle.current_incarnation(0), a);
    assert!(lifecycle.root_referenced(a));
    assert!(!lifecycle.switch_in_progress_references(a));
    assert_eq!(lifecycle.root_target_mask(ROOT_A), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 0);
}

#[test]
fn paused_before_hardware_installation_retains_both_roots() {
    let (lifecycle, a, b) = setup_ab();
    let activation = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("activation");
    assert!(activation.is_transition());
    assert_eq!(activation.old_root(), ROOT_A);
    assert_eq!(activation.new_root(), ROOT_B);
    assert_eq!(activation.old_incarnation(), a);
    assert_eq!(activation.new_incarnation(), b);
    assert_eq!(activation.cpu(), 0);
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert_eq!(lifecycle.current_incarnation(0), a);
    assert!(lifecycle.switch_in_progress_references(a));
    assert!(lifecycle.switch_in_progress_references(b));
    assert!(lifecycle.root_referenced(a));
    assert!(lifecycle.root_referenced(b));
    assert!(!lifecycle.root_inactive(a));
    assert!(!lifecycle.root_inactive(b));
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_B);
    assert_eq!(lifecycle.current_incarnation(0), b);
    assert!(!lifecycle.switch_in_progress_references(a));
    assert!(!lifecycle.switch_in_progress_references(b));
    assert!(!lifecycle.root_referenced(a));
    assert!(lifecycle.root_referenced(b));
}

#[test]
fn incoming_and_outgoing_roots_are_in_shootdown_snapshot_for_whole_switch() {
    let (lifecycle, _a, b) = setup_ab();
    assert_eq!(lifecycle.root_target_mask(ROOT_A), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 0);
    let activation = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("activation");
    assert_eq!(lifecycle.root_target_mask(ROOT_A), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 1);
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.root_target_mask(ROOT_A), 0);
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 1);
}

#[test]
fn handoff_snapshot_names_next_root_before_activation() {
    let (lifecycle, a, b) = setup_ab();
    lifecycle.begin_handoff(0, ROOT_B, b);
    assert_eq!(lifecycle.root_target_mask(ROOT_A), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 1);
    assert!(lifecycle.switch_in_progress_references(a));
    assert!(lifecycle.switch_in_progress_references(b));
    let activation = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("activation");
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_B);
    assert!(lifecycle.switch_in_progress_references(b));
    lifecycle.end_handoff(0);
    assert!(!lifecycle.switch_in_progress_references(a));
    assert!(!lifecycle.switch_in_progress_references(b));
    assert!(!lifecycle.root_referenced(a));
    assert!(lifecycle.root_referenced(b));
}

#[test]
fn failed_activation_preserves_previous_state_and_exclusion() {
    let (lifecycle, a, b) = setup_ab();
    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("retirement marker");
    assert!(lifecycle.is_retiring(b));
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_B, b).err(),
        Some(ActivationError::Retiring)
    );
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert_eq!(lifecycle.current_incarnation(0), a);
    assert!(!lifecycle.switch_in_progress_references(a));
    assert!(!lifecycle.switch_in_progress_references(b));
    assert_eq!(lifecycle.root_target_mask(ROOT_A), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 0);
    assert!(lifecycle.lease_root(ROOT_B, b).is_none());
    lifecycle.finish_retirement(retirement);
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_B, b).err(),
        Some(ActivationError::Stale)
    );
    let fresh = register(&lifecycle, ROOT_B);
    let activation = lifecycle
        .begin_activation(0, ROOT_B, fresh)
        .expect("activation after fresh registration");
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_B);
}

#[test]
fn retiring_current_root_rejects_same_root_activation() {
    let (lifecycle, a, b) = setup_ab();
    let retirement = lifecycle
        .begin_retirement(ROOT_A, a)
        .expect("retirement marker");
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_A, a).err(),
        Some(ActivationError::Retiring)
    );
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert_eq!(lifecycle.current_incarnation(0), a);
    // A different live root can still be activated away from the retiring current root.
    let activation = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("switch away from retiring root");
    assert!(lifecycle.root_referenced(a));
    lifecycle.complete_activation(activation);
    assert!(!lifecycle.root_referenced(a));
    assert!(lifecycle.root_inactive(a));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn retired_incarnation_cannot_cross_release_and_marker_does_not_follow_physical_reuse() {
    let lifecycle = RootLifecycle::new();
    let old = register(&lifecycle, ROOT_A);
    let retirement = lifecycle
        .begin_retirement(ROOT_A, old)
        .expect("retirement marker");
    assert!(lifecycle.root_inactive(old));
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_A, old).err(),
        Some(ActivationError::Retiring)
    );
    assert!(lifecycle.lease_root(ROOT_A, old).is_none());
    assert_eq!(
        lifecycle.register_root(ROOT_A).err(),
        Some(RegistrationError::AlreadyRegistered)
    );
    lifecycle.finish_retirement(retirement);
    // The old pending request is stale now and cannot be admitted after release.
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_A, old).err(),
        Some(ActivationError::Stale)
    );
    assert!(lifecycle.lease_root(ROOT_A, old).is_none());
    assert!(!lifecycle.root_referenced(old));
    assert!(!lifecycle.root_inactive(old));

    // The recycled physical frame receives a distinct incarnation; the old marker is gone.
    let new = register(&lifecycle, ROOT_A);
    assert_ne!(old, new);
    assert!(!lifecycle.is_retiring(new));
    let lease = lifecycle.lease_root(ROOT_A, new).expect("new owner lease");
    assert_eq!(lease.root(), ROOT_A);
    assert_eq!(lease.incarnation(), new);
    drop(lease);
    let activation = lifecycle
        .begin_activation(1, ROOT_A, new)
        .expect("new owner activates");
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(1), ROOT_A);
    assert_eq!(lifecycle.current_incarnation(1), new);
    assert!(!lifecycle.root_referenced(old));
    assert_eq!(
        lifecycle.begin_activation(2, ROOT_A, old).err(),
        Some(ActivationError::Stale)
    );
}

#[test]
fn retirement_rejects_unaligned_root_before_touching_lifecycle_state() {
    let lifecycle = RootLifecycle::new();
    let root = register(&lifecycle, ROOT_A);
    assert_eq!(
        lifecycle.begin_retirement(ROOT_A + 0x800, root).err(),
        Some(RetirementError::InvalidRoot)
    );
    assert!(lifecycle.validate_active_binding(ROOT_A, root));
    assert!(lifecycle.root_inactive(root));
    let retirement = lifecycle
        .begin_retirement(ROOT_A, root)
        .expect("aligned exclusive retirement");
    assert!(!lifecycle.validate_active_binding(ROOT_A, root));
    lifecycle.finish_retirement(retirement);
    assert_eq!(
        lifecycle.begin_retirement(ROOT_A + 0x800, root).err(),
        Some(RetirementError::InvalidRoot)
    );
    assert_eq!(
        lifecycle.begin_retirement(ROOT_A, root).err(),
        Some(RetirementError::Stale)
    );
}

#[test]
fn never_published_root_gets_no_retirement_or_activation_exemption() {
    let lifecycle = RootLifecycle::new();
    let old = register(&lifecycle, ROOT_D);
    assert!(!lifecycle.root_referenced(old));
    let retirement = lifecycle
        .begin_retirement(ROOT_D, old)
        .expect("exclusive retirement marker");
    // The removed ever-published shortcut would have labeled this never-published root as
    // exempt and let a later activation proceed under the old incarnation.
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_D, old).err(),
        Some(ActivationError::Retiring)
    );
    assert!(lifecycle.root_inactive(old));
    lifecycle.finish_retirement(retirement);
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_D, old).err(),
        Some(ActivationError::Stale)
    );
    assert!(lifecycle.lease_root(ROOT_D, old).is_none());
    let fresh = register(&lifecycle, ROOT_D);
    let activation = lifecycle
        .begin_activation(0, ROOT_D, fresh)
        .expect("fresh incarnation activates without inheriting the old marker");
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_incarnation(0), fresh);
}

#[test]
fn stale_incarnation_rejects_wrong_physical_root() {
    let lifecycle = RootLifecycle::new();
    let a = register(&lifecycle, ROOT_A);
    assert!(lifecycle.validate_binding(ROOT_A, a));
    assert!(!lifecycle.validate_binding(ROOT_B, a));
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_B, a).err(),
        Some(ActivationError::Stale)
    );
    assert!(lifecycle.lease_root(ROOT_B, a).is_none());
    assert_eq!(
        lifecycle.begin_retirement(ROOT_B, a).err(),
        Some(RetirementError::Stale)
    );
    assert_eq!(lifecycle.registered_root(a), Some(ROOT_A));
    assert_eq!(lifecycle.registered_root(RootIncarnation::NONE), None);
}

#[test]
fn retirement_waits_for_an_in_progress_activation_to_finish() {
    let (lifecycle, a, b) = setup_ab();
    let activation = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("activation");
    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("retirement marker");
    assert!(lifecycle.is_retiring(b));
    assert!(lifecycle.switch_in_progress_references(b));
    assert!(lifecycle.root_referenced(b));
    assert!(!lifecycle.root_inactive(b));
    lifecycle.complete_activation(activation);
    assert!(!lifecycle.switch_in_progress_references(b));
    assert!(lifecycle.root_referenced(b));
    assert!(!lifecycle.root_inactive(b));
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 1);
    lifecycle.finish_retirement(retirement);
    assert!(!lifecycle.is_retiring(b));
    assert!(!lifecycle.root_referenced(a));
}

#[test]
fn retirement_of_old_root_waits_for_switch_away() {
    let (lifecycle, a, b) = setup_ab();
    let activation = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("activation");
    let retirement = lifecycle
        .begin_retirement(ROOT_A, a)
        .expect("retirement marker");
    assert!(lifecycle.switch_in_progress_references(a));
    assert!(lifecycle.root_referenced(a));
    assert!(!lifecycle.root_inactive(a));
    lifecycle.complete_activation(activation);
    assert!(!lifecycle.switch_in_progress_references(a));
    assert!(!lifecycle.root_referenced(a));
    assert!(lifecycle.root_inactive(a));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn negative_control_current_only_target_snapshot_misses_incoming_root() {
    let (lifecycle, _a, b) = setup_ab();
    let activation = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("activation");
    // The rejected revision published only `current` and answered shooter queries from that
    // single field. During the installation-before-publication interval that query misses CPU 0
    // while the consistent snapshot includes the incoming CPU for the same state.
    let old_current_only_target = |cpu: usize, root: u64| lifecycle.current_root(cpu) == root;
    assert!(!old_current_only_target(0, ROOT_B));
    assert_ne!(lifecycle.root_target_mask(ROOT_B) & 1, 0);
    // Negative control for the removed early-current-publication ordering: current still names
    // the outgoing root throughout the open activation and only changes at completion.
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_B);
}

#[test]
fn wait_for_switch_departure_blocks_proven_loop_until_departure() {
    let (lifecycle, _a, b) = setup_ab();
    let lifecycle = Arc::new(lifecycle);
    lifecycle.begin_handoff(0, ROOT_B, b);
    let paused = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let worker_lifecycle = Arc::clone(&lifecycle);
    let worker_paused = Arc::clone(&paused);
    let worker_release = Arc::clone(&release);
    let worker = thread::spawn(move || {
        let activation = worker_lifecycle
            .begin_activation(0, ROOT_B, b)
            .expect("activation");
        worker_paused.store(true, StdOrdering::Release);
        while !worker_release.load(StdOrdering::Acquire) {
            core::hint::spin_loop();
        }
        worker_lifecycle.complete_activation(activation);
        worker_lifecycle.end_handoff(0);
    });
    while !paused.load(StdOrdering::Acquire) {
        core::hint::spin_loop();
    }
    let waiter_lifecycle = Arc::clone(&lifecycle);
    let entered = Arc::new(AtomicBool::new(false));
    let returned = Arc::new(AtomicBool::new(false));
    let entered_waiter = Arc::clone(&entered);
    let returned_waiter = Arc::clone(&returned);
    let waiter = thread::spawn(move || {
        let mut first = true;
        waiter_lifecycle.wait_for_switch_departure_with(b, || {
            if first {
                entered_waiter.store(true, StdOrdering::Release);
                first = false;
            }
        });
        let observed = waiter_lifecycle.current_root(0);
        returned_waiter.store(true, StdOrdering::Release);
        observed
    });
    while !entered.load(StdOrdering::Acquire) {
        core::hint::spin_loop();
    }
    assert!(!returned.load(StdOrdering::Acquire));
    release.store(true, StdOrdering::Release);
    let observed = waiter.join().expect("waiter");
    worker.join().expect("worker");
    assert_eq!(observed, ROOT_B);
    assert!(!lifecycle.root_referenced(_a));
}

#[test]
fn deferred_root_lease_prevents_retirement_drain_until_release() {
    let (lifecycle, a, _b) = setup_ab();
    let lease = lifecycle.lease_root(ROOT_A, a).expect("root lease");
    assert!(lifecycle.has_leases(a));
    let retirement = lifecycle
        .begin_retirement(ROOT_A, a)
        .expect("retirement marker");
    assert!(lifecycle.has_leases(a));
    assert!(!lifecycle.root_inactive(a));
    drop(lease);
    assert!(!lifecycle.has_leases(a));
    assert!(!lifecycle.switch_in_progress_references(a));
    assert!(lifecycle.root_referenced(a));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn lease_on_never_published_root_is_inactive_after_release() {
    let lifecycle = RootLifecycle::new();
    let d = register(&lifecycle, ROOT_D);
    let lease = lifecycle.lease_root(ROOT_D, d).expect("root lease");
    assert!(lifecycle.has_leases(d));
    let retirement = lifecycle
        .begin_retirement(ROOT_D, d)
        .expect("retirement marker");
    assert!(!lifecycle.root_inactive(d));
    drop(lease);
    assert!(lifecycle.root_inactive(d));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn retiring_root_refuses_new_root_leases() {
    let lifecycle = RootLifecycle::new();
    let b = register(&lifecycle, ROOT_B);
    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("retirement marker");
    assert!(lifecycle.lease_root(ROOT_B, b).is_none());
    assert!(!lifecycle.has_leases(b));
    lifecycle.finish_retirement(retirement);
    assert!(lifecycle.lease_root(ROOT_B, b).is_none());
    let fresh = register(&lifecycle, ROOT_B);
    let lease = lifecycle
        .lease_root(ROOT_B, fresh)
        .expect("lease after fresh registration");
    assert!(lifecycle.has_leases(fresh));
    drop(lease);
}

#[test]
fn lease_capacity_refuses_without_partial_lease_or_bypassing_marker() {
    let (lifecycle, _a, b) = setup_ab();
    let mut leases = Vec::new();
    for index in 0..MAX_LEASE_SLOTS {
        let root = ROOT_C.saturating_add((index as u64).saturating_mul(0x1000));
        let token = register(&lifecycle, root);
        leases.push(lifecycle.lease_root(root, token).expect("lease"));
    }
    let extra_root = ROOT_C.saturating_add((MAX_LEASE_SLOTS as u64).saturating_mul(0x1000));
    let extra = register(&lifecycle, extra_root);
    assert!(lifecycle.lease_root(extra_root, extra).is_none());
    assert!(!lifecycle.has_leases(extra));
    drop(leases);
    let lease = lifecycle
        .lease_root(extra_root, extra)
        .expect("slot released");
    assert!(lifecycle.has_leases(extra));
    drop(lease);

    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("retirement marker");
    assert!(lifecycle.lease_root(ROOT_B, b).is_none());
    assert!(!lifecycle.has_leases(b));
    lifecycle.finish_retirement(retirement);

    // Registration capacity fails closed: no root without a valid incarnation can be admitted.
    let lifecycle = RootLifecycle::new();
    let mut roots = Vec::new();
    for index in 0..MAX_ROOTS {
        let root = ROOT_A.saturating_add((index as u64).saturating_mul(0x1000));
        roots.push(lifecycle.register_root(root).expect("registered root"));
    }
    let overflow = ROOT_A.saturating_add((MAX_ROOTS as u64).saturating_mul(0x1000));
    assert_eq!(
        lifecycle.register_root(overflow).err(),
        Some(RegistrationError::Capacity)
    );
    // Before an unrelated slot opens, the refused root has no incarnation and cannot bypass
    // registration through activation, lease or retirement APIs.
    let stale_owner = roots[0];
    assert!(lifecycle.lease_root(overflow, stale_owner).is_none());
    assert_eq!(
        lifecycle.begin_activation(0, overflow, stale_owner).err(),
        Some(ActivationError::Stale)
    );
    assert_eq!(
        lifecycle.begin_retirement(overflow, stale_owner).err(),
        Some(RetirementError::Stale)
    );
    // Retire and finish one unrelated root; its old token is stale forever. The refused overflow
    // physical root can now be registered independently and is not affected by the old marker.
    let freed_root = ROOT_A;
    let retirement = lifecycle
        .begin_retirement(freed_root, stale_owner)
        .expect("retirement marker");
    lifecycle.finish_retirement(retirement);
    assert_eq!(
        lifecycle.begin_activation(0, freed_root, stale_owner).err(),
        Some(ActivationError::Stale)
    );
    let overflow_token = lifecycle
        .register_root(overflow)
        .expect("slot and overflow root registered");
    assert_ne!(overflow_token, stale_owner);
    assert!(!lifecycle.is_retiring(overflow_token));
    let lease = lifecycle
        .lease_root(overflow, overflow_token)
        .expect("overflow lease admitted");
    drop(lease);
    assert_eq!(
        lifecycle.begin_activation(0, overflow, stale_owner).err(),
        Some(ActivationError::Stale)
    );
    assert_eq!(
        lifecycle.begin_activation(0, freed_root, stale_owner).err(),
        Some(ActivationError::Stale)
    );
    let activation = lifecycle
        .begin_activation(0, overflow, overflow_token)
        .expect("overflow activation admitted");
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), overflow);
    assert_eq!(lifecycle.current_incarnation(0), overflow_token);
}

#[test]
fn multiple_leases_on_one_root_release_only_after_the_last() {
    let lifecycle = RootLifecycle::new();
    let c = register(&lifecycle, ROOT_C);
    let first = lifecycle.lease_root(ROOT_C, c).expect("first lease");
    let second = lifecycle.lease_root(ROOT_C, c).expect("second lease");
    assert!(lifecycle.has_leases(c));
    drop(first);
    assert!(lifecycle.has_leases(c));
    drop(second);
    assert!(!lifecycle.has_leases(c));
}

#[test]
fn dropping_activation_without_completion_clears_transition() {
    let (lifecycle, a, b) = setup_ab();
    {
        let activation = lifecycle
            .begin_activation(0, ROOT_B, b)
            .expect("activation");
        assert!(lifecycle.switch_in_progress_references(b));
        drop(activation);
    }
    assert!(!lifecycle.switch_in_progress_references(a));
    assert!(!lifecycle.switch_in_progress_references(b));
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert_eq!(lifecycle.current_incarnation(0), a);
}

#[test]
fn same_root_switch_is_not_a_new_activation() {
    let (lifecycle, a, _b) = setup_ab();
    let activation = lifecycle
        .begin_activation(0, ROOT_A, a)
        .expect("same-root switch");
    assert!(!activation.is_transition());
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert_eq!(lifecycle.current_incarnation(0), a);
    assert!(!lifecycle.switch_in_progress_references(a));
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_A);
}

#[test]
fn concurrent_activation_while_transition_open_is_busy() {
    let (lifecycle, _a, b) = setup_ab();
    let c = register(&lifecycle, ROOT_C);
    let activation = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("activation");
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_C, c).err(),
        Some(ActivationError::Busy)
    );
    lifecycle.complete_activation(activation);
}

#[test]
fn duplicate_retirement_marker_is_rejected() {
    let lifecycle = RootLifecycle::new();
    let c = register(&lifecycle, ROOT_C);
    let retirement = lifecycle
        .begin_retirement(ROOT_C, c)
        .expect("retirement marker");
    assert_eq!(
        lifecycle.begin_retirement(ROOT_C, c).err(),
        Some(RetirementError::AlreadyRetiring)
    );
    lifecycle.finish_retirement(retirement);
    assert_eq!(
        lifecycle.begin_retirement(ROOT_C, c).err(),
        Some(RetirementError::Stale)
    );
    let fresh = register(&lifecycle, ROOT_C);
    let next = lifecycle
        .begin_retirement(ROOT_C, fresh)
        .expect("fresh marker");
    lifecycle.finish_retirement(next);
}

#[test]
fn transitions_on_multiple_cpus_are_independent() {
    let lifecycle = RootLifecycle::new();
    let a = register(&lifecycle, ROOT_A);
    let b = register(&lifecycle, ROOT_B);
    let c = register(&lifecycle, ROOT_C);
    let d = register(&lifecycle, ROOT_D);
    assert!(lifecycle.initialize_current(0, ROOT_A, a));
    assert!(lifecycle.initialize_current(1, ROOT_C, c));
    let first = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("cpu0 activation");
    let second = lifecycle
        .begin_activation(1, ROOT_D, d)
        .expect("cpu1 activation");
    assert!(lifecycle.switch_in_progress_references(a));
    assert!(lifecycle.switch_in_progress_references(b));
    assert!(lifecycle.switch_in_progress_references(c));
    assert!(lifecycle.switch_in_progress_references(d));
    assert_eq!(lifecycle.root_target_mask(ROOT_A), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_C), 2);
    assert_eq!(lifecycle.root_target_mask(ROOT_D), 2);
    lifecycle.complete_activation(first);
    assert!(!lifecycle.switch_in_progress_references(a));
    assert!(!lifecycle.switch_in_progress_references(b));
    assert!(lifecycle.root_referenced(b));
    assert!(lifecycle.switch_in_progress_references(c));
    lifecycle.complete_activation(second);
    assert!(!lifecycle.switch_in_progress_references(c));
    assert!(!lifecycle.switch_in_progress_references(d));
    assert!(lifecycle.root_referenced(d));
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_D), 2);
}

#[test]
fn paused_activation_and_completion_are_serialized_with_snapshot_observer() {
    let (lifecycle, _a, b) = setup_ab();
    let lifecycle = Arc::new(lifecycle);
    let release = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let worker_lifecycle = Arc::clone(&lifecycle);
    let worker_release = Arc::clone(&release);
    let worker_started = Arc::clone(&started);
    let worker = thread::spawn(move || {
        let activation = worker_lifecycle
            .begin_activation(0, ROOT_B, b)
            .expect("activation");
        worker_started.store(true, StdOrdering::Release);
        while !worker_release.load(StdOrdering::Acquire) {
            core::hint::spin_loop();
        }
        worker_lifecycle.complete_activation(activation);
    });
    while !started.load(StdOrdering::Acquire) {
        core::hint::spin_loop();
    }
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_A), 1);
    release.store(true, StdOrdering::Release);
    worker.join().expect("worker");
    assert_eq!(lifecycle.root_target_mask(ROOT_B), 1);
    assert_eq!(lifecycle.root_target_mask(ROOT_A), 0);
}

#[test]
fn switch_pause_hook_is_inert_when_disarmed() {
    let counter = AtomicU64::new(0);
    disarm_switch_pause();
    switch_pause(SwitchStage::AfterFinalSync, 0);
    counter.fetch_add(1, StdOrdering::Relaxed);
    assert_eq!(counter.load(StdOrdering::Relaxed), 1);
}

fn assert_irq_state_preserved<T>(enabled: bool, operation: impl FnOnce() -> T) -> T {
    host_lock::set_irq_enabled(enabled);
    let value = operation();
    assert_eq!(
        host_lock::irq_enabled(),
        enabled,
        "lifecycle acquisition must restore the caller's prior IRQ state"
    );
    value
}

#[test]
fn lifecycle_lock_masks_irqs_and_restores_nested_prior_state() {
    let lifecycle = RootLifecycle::new();
    host_lock::set_irq_enabled(true);
    {
        let _guard = lifecycle.lock_guard();
        assert!(!host_lock::irq_enabled(), "interruptible lifecycle owner");
    }
    assert!(host_lock::irq_enabled());

    // An already-interrupt-disabled caller (for example a scheduler critical section) must
    // remain masked after the lifecycle guard drops.
    host_lock::set_irq_enabled(false);
    {
        let _guard = lifecycle.lock_guard();
        assert!(!host_lock::irq_enabled());
    }
    assert!(!host_lock::irq_enabled());
    host_lock::set_irq_enabled(true);
}

#[test]
fn lifecycle_owner_with_masked_irqs_prevents_timer_try_steal_deadlock() {
    let lifecycle = Arc::new(RootLifecycle::new());
    let token = lifecycle.register_root(ROOT_A).expect("root registration");
    let scheduler_slot = Arc::new(std::sync::Mutex::new(()));
    let (slot_held_tx, slot_held_rx) = std::sync::mpsc::channel();

    host_lock::set_irq_enabled(true);
    let owner_guard = lifecycle.lock_guard();
    assert!(
        !host_lock::irq_enabled(),
        "timer interrupt must not interrupt the lifecycle owner"
    );

    // CPU 1 holds its scheduler slot while spinning for the lifecycle interlock in
    // begin_handoff/lease admission.
    let contender_lifecycle = Arc::clone(&lifecycle);
    let contender_slot = Arc::clone(&scheduler_slot);
    let contender = thread::spawn(move || {
        let _slot_guard = contender_slot.lock().expect("scheduler slot");
        slot_held_tx.send(()).expect("slot signal");
        let lease = contender_lifecycle.lease_root(ROOT_A, token);
        let admitted = lease.is_some();
        drop(lease);
        admitted
    });
    slot_held_rx.recv().expect("CPU 1 holds scheduler slot");

    // Simulate the timer ISR trying to steal from CPU 1. With interrupts masked on the
    // lifecycle owner this path is unreachable; without masking, taking the scheduler slot
    // would deadlock against CPU 1 waiting for the lifecycle lock.
    if host_lock::irq_enabled() {
        panic!("timer tick could enter try_steal while the lifecycle lock is held");
    }
    assert!(
        scheduler_slot.try_lock().is_err(),
        "CPU 1 owns the scheduler slot that timer try_steal would block on"
    );

    drop(owner_guard); // releases lifecycle lock, then restores IRQ state
    assert!(host_lock::irq_enabled());
    let admitted = contender.join().expect("contending handoff completes");
    assert!(admitted);
}

#[test]
fn all_lifecycle_acquisition_paths_restore_irq_state() {
    for enabled in [true, false] {
        let lifecycle = RootLifecycle::new();
        let a = assert_irq_state_preserved(enabled, || {
            lifecycle.register_root(ROOT_A).expect("register A")
        });
        let b = assert_irq_state_preserved(enabled, || {
            lifecycle.register_root(ROOT_B).expect("register B")
        });
        let _ = assert_irq_state_preserved(enabled, || lifecycle.register_root(ROOT_A).err());
        let _ = assert_irq_state_preserved(enabled, || lifecycle.register_root(0).err());
        let _ = assert_irq_state_preserved(enabled, || lifecycle.validate_binding(ROOT_A, a));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.validate_binding(ROOT_B, a));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.registered_root(a));
        let _ = assert_irq_state_preserved(enabled, || {
            lifecycle.registered_root(RootIncarnation::NONE)
        });
        let _ = assert_irq_state_preserved(enabled, || lifecycle.initialize_current(0, ROOT_A, a));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.initialize_current(0, ROOT_A, b));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.initialize_current(1, ROOT_A, a));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.current_root(0));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.current_incarnation(0));
        assert_irq_state_preserved(enabled, || lifecycle.begin_handoff(0, ROOT_B, b));
        assert_irq_state_preserved(enabled, || lifecycle.end_handoff(0));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.root_target_mask(ROOT_A));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.switch_in_progress_references(a));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.root_referenced(a));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.root_inactive(b));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.cpu_references_incarnation(0, a));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.is_retiring(b));

        let activation = assert_irq_state_preserved(enabled, || {
            lifecycle
                .begin_activation(0, ROOT_B, b)
                .expect("activation")
        });
        let _ =
            assert_irq_state_preserved(enabled, || lifecycle.begin_activation(0, ROOT_B, b).err());
        let _ = assert_irq_state_preserved(enabled, || lifecycle.lease_root(ROOT_B, b).is_some());
        assert_irq_state_preserved(enabled, || lifecycle.complete_activation(activation));
        let dropped_activation = assert_irq_state_preserved(enabled, || {
            lifecycle
                .begin_activation(0, ROOT_B, b)
                .expect("activation to drop")
        });
        assert_irq_state_preserved(enabled, || drop(dropped_activation));

        let lease = assert_irq_state_preserved(enabled, || {
            lifecycle.lease_root(ROOT_A, a).expect("lease A")
        });
        let _ = assert_irq_state_preserved(enabled, || lifecycle.has_leases(a));
        assert_irq_state_preserved(enabled, || drop(lease));

        let _ = assert_irq_state_preserved(enabled, || lifecycle.current_binding(0));
        let borrow = assert_irq_state_preserved(enabled, || {
            lifecycle.borrow_root(ROOT_A, a).expect("borrow A")
        });
        let _ = assert_irq_state_preserved(enabled, || lifecycle.has_borrows(a));
        let _ = assert_irq_state_preserved(enabled, || lifecycle.borrow_count(a));
        assert_irq_state_preserved(enabled, || drop(borrow));
        assert_irq_state_preserved(enabled, || lifecycle.wait_for_borrow_drain(a));
        assert_irq_state_preserved(enabled, || lifecycle.claim_mapping_pin(a));
        assert_irq_state_preserved(enabled, || lifecycle.release_mapping_pin(a));

        let retirement = assert_irq_state_preserved(enabled, || {
            lifecycle.begin_retirement(ROOT_A, a).expect("retirement A")
        });
        let _ = assert_irq_state_preserved(enabled, || lifecycle.begin_retirement(ROOT_A, a).err());
        let _ = assert_irq_state_preserved(enabled, || {
            lifecycle
                .begin_retirement(ROOT_B, RootIncarnation::NONE)
                .err()
        });
        let _ = assert_irq_state_preserved(enabled, || lifecycle.lease_root(ROOT_A, a).is_none());
        assert_irq_state_preserved(enabled, || lifecycle.finish_retirement(retirement));
        assert_irq_state_preserved(enabled, || lifecycle.wait_for_switch_departure(a));
    }
}

#[test]
fn retired_lease_drop_restores_both_enabled_and_already_masked_irq_state() {
    for enabled in [true, false] {
        let lifecycle = RootLifecycle::new();
        let token = lifecycle.register_root(ROOT_A).expect("root");
        host_lock::set_irq_enabled(enabled);
        let lease = lifecycle.lease_root(ROOT_A, token).expect("lease");
        assert_eq!(host_lock::irq_enabled(), enabled);
        drop(lease);
        assert_eq!(
            host_lock::irq_enabled(),
            enabled,
            "RootLease::drop must release its acquisition and restore prior IRQ state"
        );
    }
    host_lock::set_irq_enabled(true);
}

#[test]
fn current_binding_reports_both_root_and_incarnation_atomically() {
    let (lifecycle, a, _b) = setup_ab();
    assert_eq!(lifecycle.current_binding(0), Some((ROOT_A, a)));
    assert_eq!(lifecycle.current_binding(1), None);
    assert_eq!(
        lifecycle.current_binding(MAX_CPUS),
        None,
        "invalid CPU has no current binding"
    );
}

#[test]
fn borrow_root_requires_a_live_active_aligned_incarnation() {
    let (lifecycle, a, b) = setup_ab();
    assert!(lifecycle.borrow_root(ROOT_A, a).is_some());
    assert!(
        lifecycle
            .borrow_root(ROOT_A, RootIncarnation::NONE)
            .is_none()
    );
    assert!(lifecycle.borrow_root(ROOT_B, a).is_none());
    assert!(lifecycle.borrow_root(ROOT_A + 0x800, a).is_none());
    assert!(lifecycle.borrow_root(0, a).is_none());
    assert!(lifecycle.borrow_root(ROOT_B, b).is_some());

    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("retirement marker");
    assert!(lifecycle.borrow_root(ROOT_B, b).is_none());
    lifecycle.finish_retirement(retirement);
    assert!(lifecycle.borrow_root(ROOT_B, b).is_none());
    assert!(!lifecycle.has_borrows(b));
    assert_eq!(lifecycle.borrow_count(b), 0);
}

#[test]
fn retirement_with_borrows_becomes_pending_and_waits_for_drain() {
    let lifecycle = RootLifecycle::new();
    let b = register(&lifecycle, ROOT_B);
    let first = lifecycle.borrow_root(ROOT_B, b).expect("first borrow");
    let second = lifecycle.borrow_root(ROOT_B, b).expect("second borrow");
    assert!(lifecycle.has_borrows(b));
    assert_eq!(lifecycle.borrow_count(b), 2);

    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("retirement intent is admitted while borrowed");
    assert!(retirement.had_borrows());
    assert!(lifecycle.is_retiring(b));
    assert!(lifecycle.borrow_root(ROOT_B, b).is_none());
    assert!(lifecycle.lease_root(ROOT_B, b).is_none());
    assert!(!lifecycle.root_inactive(b));
    assert_eq!(lifecycle.borrow_count(b), 2);

    drop(first);
    assert_eq!(lifecycle.borrow_count(b), 1);
    assert!(!lifecycle.root_inactive(b));
    drop(second);
    assert_eq!(lifecycle.borrow_count(b), 0);
    retirement.wait_for_deferred_reclamation();
    assert!(lifecycle.root_inactive(b));
    lifecycle.finish_retirement(retirement);
    assert!(!lifecycle.validate_binding(ROOT_B, b));
    assert_eq!(
        lifecycle.begin_retirement(ROOT_B, b).err(),
        Some(RetirementError::Stale)
    );
}

#[test]
fn deferred_reclamation_waits_for_borrows_and_cpu_departure() {
    let lifecycle = RootLifecycle::new();
    let a = register(&lifecycle, ROOT_A);
    let b = register(&lifecycle, ROOT_B);
    assert!(lifecycle.initialize_current(0, ROOT_B, b));
    let lifecycle = Arc::new(lifecycle);
    let borrow = lifecycle.borrow_root(ROOT_B, b).expect("borrow");
    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("pending retirement");
    assert!(retirement.had_borrows());
    let entered = Arc::new(AtomicBool::new(false));
    let returned = Arc::new(AtomicBool::new(false));
    let waiter_lifecycle = Arc::clone(&lifecycle);
    let waiter_entered = Arc::clone(&entered);
    let waiter_returned = Arc::clone(&returned);
    let waiter = thread::spawn(move || {
        let mut first = true;
        waiter_lifecycle.wait_for_deferred_reclamation_with(b, || {
            if first {
                waiter_entered.store(true, StdOrdering::Release);
                first = false;
            }
        });
        waiter_returned.store(true, StdOrdering::Release);
    });
    while !entered.load(StdOrdering::Acquire) {
        core::hint::spin_loop();
    }
    assert!(!returned.load(StdOrdering::Acquire));
    drop(borrow);
    thread::sleep(std::time::Duration::from_millis(10));
    assert!(
        !returned.load(StdOrdering::Acquire),
        "a still-current CPU must retain the deferred root until departure"
    );
    let activation = lifecycle
        .begin_activation(0, ROOT_A, a)
        .expect("switch away from retiring root");
    lifecycle.complete_activation(activation);
    waiter.join().expect("waiter");
    assert!(returned.load(StdOrdering::Acquire));
    assert!(lifecycle.root_inactive(b));
    lifecycle.finish_retirement(retirement);
    assert!(!lifecycle.validate_binding(ROOT_B, b));
}

#[test]
fn borrowed_activation_admitted_only_with_matching_borrow_witness() {
    let lifecycle = RootLifecycle::new();
    let a = register(&lifecycle, ROOT_A);
    let b = register(&lifecycle, ROOT_B);
    assert!(lifecycle.initialize_current(0, ROOT_A, a));
    let borrow = lifecycle.borrow_root(ROOT_B, b).expect("target borrow");
    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("pending retirement");
    assert!(retirement.had_borrows());
    assert_eq!(
        lifecycle.begin_activation(1, ROOT_B, b).err(),
        Some(ActivationError::Retiring),
        "an unrelated activation must still refuse the retiring root"
    );
    let activation = lifecycle
        .begin_borrowed_activation(1, ROOT_B, b, &borrow)
        .expect("already-admitted borrower may install and restore its root");
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_binding(1), Some((ROOT_B, b)));
    drop(borrow);
    assert_eq!(lifecycle.borrow_count(b), 0);
    let activation = lifecycle
        .begin_activation(1, ROOT_A, a)
        .expect("departure from retiring root");
    lifecycle.complete_activation(activation);
    retirement.wait_for_deferred_reclamation();
    assert!(lifecycle.root_inactive(b));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn borrowed_root_lifetime_is_preserved_until_exactly_once_retirement() {
    let lifecycle = RootLifecycle::new();
    let old = register(&lifecycle, ROOT_A);
    let borrow = lifecycle.borrow_root(ROOT_A, old).expect("borrow");
    let retirement = lifecycle
        .begin_retirement(ROOT_A, old)
        .expect("retirement intent while borrowed");
    assert!(retirement.had_borrows());
    assert_eq!(lifecycle.registered_root(old), Some(ROOT_A));
    assert!(lifecycle.is_retiring(old));
    assert!(lifecycle.borrow_root(ROOT_A, old).is_none());
    assert_eq!(
        lifecycle.register_root(ROOT_A).err(),
        Some(RegistrationError::AlreadyRegistered)
    );
    drop(borrow);
    retirement.wait_for_deferred_reclamation();
    assert!(lifecycle.root_inactive(old));
    lifecycle.finish_retirement(retirement);
    assert!(lifecycle.borrow_root(ROOT_A, old).is_none());
    assert_eq!(
        lifecycle.begin_retirement(ROOT_A, old).err(),
        Some(RetirementError::Stale)
    );
    let fresh = register(&lifecycle, ROOT_A);
    assert_ne!(fresh, old);
    assert!(lifecycle.borrow_root(ROOT_A, old).is_none());
    assert!(
        lifecycle.begin_retirement(ROOT_A, fresh).is_ok(),
        "fresh incarnation is independently retirable after exact retirement"
    );
}

#[test]
fn saturated_borrow_counter_does_not_decrement_an_existing_borrow() {
    let (lifecycle, a, _b) = setup_ab();
    let index = a.slot().expect("registered slot");
    let slot = lifecycle.roots.get(index).expect("root slot");
    slot.borrows.store(u32::MAX, StdOrdering::SeqCst);
    assert!(
        lifecycle.borrow_root(ROOT_A, a).is_none(),
        "borrow admission fails closed at counter exhaustion"
    );
    assert_eq!(
        slot.borrows.load(StdOrdering::SeqCst),
        u32::MAX,
        "a refused borrow must not drop and decrement an existing reference count"
    );
    slot.borrows.store(0, StdOrdering::SeqCst);
    let borrow = lifecycle.borrow_root(ROOT_A, a).expect("fresh borrow");
    assert_eq!(lifecycle.borrow_count(a), 1);
    drop(borrow);
    assert_eq!(lifecycle.borrow_count(a), 0);
}

#[test]
fn retired_borrow_drop_restores_prior_irq_state() {
    for enabled in [true, false] {
        let lifecycle = RootLifecycle::new();
        let token = lifecycle.register_root(ROOT_A).expect("root");
        host_lock::set_irq_enabled(enabled);
        let borrow = lifecycle.borrow_root(ROOT_A, token).expect("borrow");
        assert_eq!(host_lock::irq_enabled(), enabled);
        drop(borrow);
        assert_eq!(
            host_lock::irq_enabled(),
            enabled,
            "RootBorrow::drop must release its acquisition and restore prior IRQ state"
        );
    }
    host_lock::set_irq_enabled(true);
}

#[test]
fn mapping_pin_claim_and_release_are_serialized_exactly_once() {
    for enabled in [true, false] {
        let lifecycle = RootLifecycle::new();
        let token = lifecycle.register_root(ROOT_A).expect("root");
        host_lock::set_irq_enabled(enabled);
        assert!(lifecycle.claim_mapping_pin(token));
        assert!(!lifecycle.claim_mapping_pin(token));
        assert!(lifecycle.release_mapping_pin(token));
        assert!(!lifecycle.release_mapping_pin(token));
        assert!(lifecycle.claim_mapping_pin(token));
        assert!(lifecycle.release_mapping_pin(token));
        assert_eq!(host_lock::irq_enabled(), enabled);
    }
    host_lock::set_irq_enabled(true);
}

#[test]
fn supplied_borrow_witness_must_match_issuer_root_and_incarnation_even_when_active() {
    let first = RootLifecycle::new();
    let a = first.register_root(ROOT_A).expect("first A");
    let b = first.register_root(ROOT_B).expect("first B");
    assert!(first.initialize_current(0, ROOT_A, a));
    let second = RootLifecycle::new();
    let fa = second.register_root(ROOT_A).expect("foreign A");
    let fb = second.register_root(ROOT_B).expect("foreign B");
    assert_eq!(fa, a, "matching numeric identity from a foreign registry");
    assert_eq!(fb, b, "matching numeric identity from a foreign registry");
    let foreign_a = second.borrow_root(ROOT_A, fa).expect("foreign A borrow");
    let foreign_b = second.borrow_root(ROOT_B, fb).expect("foreign B borrow");
    let own_b = first.borrow_root(ROOT_B, b).expect("own B borrow");

    assert_eq!(
        first
            .begin_borrowed_activation(0, ROOT_A, a, &foreign_a)
            .err(),
        Some(ActivationError::Stale),
        "active same-root activation must validate the supplied witness"
    );
    assert_eq!(
        first
            .begin_borrowed_activation(1, ROOT_B, b, &foreign_b)
            .err(),
        Some(ActivationError::Stale),
        "active changed-root activation must validate the supplied witness"
    );
    assert_eq!(
        first.begin_borrowed_activation(0, ROOT_A, a, &own_b).err(),
        Some(ActivationError::Stale),
        "a witness for another root must not activate the active same root"
    );
    assert_eq!(first.current_binding(0), Some((ROOT_A, a)));
    assert_eq!(first.current_binding(1), None);
    drop(own_b);
    drop(foreign_a);
    drop(foreign_b);

    let ordinary = first
        .begin_activation(0, ROOT_A, a)
        .expect("ordinary unborrowed active entry remains permitted");
    first.complete_activation(ordinary);
    let ordinary = first
        .begin_activation(1, ROOT_B, b)
        .expect("ordinary changed-root entry remains permitted");
    first.complete_activation(ordinary);

    let retirement = first
        .begin_retirement(ROOT_B, b)
        .expect("retirement marker");
    let foreign_b = second.borrow_root(ROOT_B, fb).expect("foreign B borrow");
    let own_a = first.borrow_root(ROOT_A, a).expect("own A borrow");
    assert_eq!(
        first
            .begin_borrowed_activation(2, ROOT_B, b, &foreign_b)
            .err(),
        Some(ActivationError::Stale),
        "retiring admission must reject a foreign witness"
    );
    assert_eq!(
        first.begin_borrowed_activation(2, ROOT_B, b, &own_a).err(),
        Some(ActivationError::Stale),
        "retiring admission must reject a mismatched root witness"
    );
    drop(own_a);
    drop(foreign_b);
    first.finish_retirement(retirement);
}

#[test]
fn contained_destruction_marker_resumes_once_and_rejects_non_retiring_roots() {
    let lifecycle = RootLifecycle::new();
    let a = lifecycle.register_root(ROOT_A).expect("register A");
    assert!(lifecycle.initialize_current(0, ROOT_A, a));
    assert!(lifecycle.resume_retirement(ROOT_A, a).is_none());
    let _retained_marker = lifecycle
        .begin_retirement(ROOT_A, a)
        .expect("publish retirement marker");
    assert!(lifecycle.is_retiring(a));
    assert!(!lifecycle.validate_active_binding(ROOT_A, a));
    assert!(lifecycle.validate_binding(ROOT_A, a));
    let resumed = lifecycle
        .resume_retirement(ROOT_A, a)
        .expect("resume retained marker");
    assert_eq!(resumed.root(), ROOT_A);
    assert_eq!(resumed.incarnation(), a);
    lifecycle.finish_retirement(resumed);
    assert!(!lifecycle.validate_binding(ROOT_A, a));
    assert!(!lifecycle.is_retiring(a));
    assert!(lifecycle.resume_retirement(ROOT_A, a).is_none());
}
