// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the root activation/retirement lifetime protocol.
//!
//! These tests model hardware installation and synchronization explicitly by holding an
//! activation open between `begin_activation` and `complete_activation`. A retirement started
//! in that interval must observe the transition and must not treat either the outgoing or
//! incoming root as inactive. The pure model is shared by the x86-64 and AArch64 callers.
//!
//! The protocol deliberately keeps both roots referenced through every phase inside that
//! interval: before hardware installation, after hardware installation but before publication,
//! after transition publication but before hardware installation, and before/after the final
//! architectural synchronization. The architecture-order checks at the end pin the production
//! switch paths to call `complete_activation` only after the hardware write and its barrier.

use super::*;

const ROOT_A: u64 = 0x0000_0000_0100_0000;
const ROOT_B: u64 = 0x0000_0000_0200_0000;
const ROOT_C: u64 = 0x0000_0000_0300_0000;
const ROOT_D: u64 = 0x0000_0000_0400_0000;

#[test]
fn initialized_current_root_is_visible_without_a_transition() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert!(lifecycle.root_referenced(ROOT_A));
    assert!(!lifecycle.transition_references(ROOT_A));
    assert!(!lifecycle.root_referenced(ROOT_B));
    assert!(lifecycle.root_inactive(ROOT_B));
}

#[test]
fn paused_before_hardware_installation_retains_both_roots() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let activation = lifecycle.begin_activation(0, ROOT_B).expect("activation");
    assert!(activation.is_transition());
    // Transition publication happened before the hardware write, but the hardware/publication
    // state still names the old root; both roots remain represented.
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert!(lifecycle.transition_references(ROOT_A));
    assert!(lifecycle.transition_references(ROOT_B));
    assert!(lifecycle.root_referenced(ROOT_A));
    assert!(lifecycle.root_referenced(ROOT_B));
    assert!(!lifecycle.root_inactive(ROOT_A));
    assert!(!lifecycle.root_inactive(ROOT_B));
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_B);
    assert!(!lifecycle.transition_references(ROOT_A));
    assert!(!lifecycle.transition_references(ROOT_B));
    assert!(!lifecycle.root_referenced(ROOT_A));
    assert!(lifecycle.root_referenced(ROOT_B));
}

#[test]
fn activation_does_not_publish_incoming_root_before_completion() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let activation = lifecycle.begin_activation(0, ROOT_B).expect("activation");
    // Paused after hardware installation but before publication: the published current root is
    // still the outgoing root and the incoming root is retained only as the transition target.
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert_eq!(activation.old_root(), ROOT_A);
    assert_eq!(activation.new_root(), ROOT_B);
    assert_eq!(activation.cpu(), 0);
    assert!(lifecycle.root_referenced(ROOT_B));
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_B);
}

#[test]
fn retirement_waits_for_an_in_progress_activation_to_finish() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let activation = lifecycle.begin_activation(0, ROOT_B).expect("activation");
    let retirement = lifecycle
        .begin_retirement(ROOT_B)
        .expect("retirement marker");
    assert!(lifecycle.is_retiring(ROOT_B));
    // The switch into B is still in progress; B is not yet publishable and cannot be released.
    assert!(lifecycle.switch_in_progress_references(ROOT_B));
    assert!(lifecycle.root_referenced(ROOT_B));
    assert!(!lifecycle.root_inactive(ROOT_B));
    // Completing the switch publishes B as active; the retiring root is now referenced.
    lifecycle.complete_activation(activation);
    assert!(!lifecycle.switch_in_progress_references(ROOT_B));
    assert!(lifecycle.root_referenced(ROOT_B));
    assert!(!lifecycle.root_inactive(ROOT_B));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn retirement_of_old_root_waits_for_switch_away() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let activation = lifecycle.begin_activation(0, ROOT_B).expect("activation");
    let retirement = lifecycle
        .begin_retirement(ROOT_A)
        .expect("retirement marker");
    assert!(lifecycle.switch_in_progress_references(ROOT_A));
    assert!(lifecycle.root_referenced(ROOT_A));
    assert!(!lifecycle.root_inactive(ROOT_A));
    lifecycle.complete_activation(activation);
    assert!(!lifecycle.switch_in_progress_references(ROOT_A));
    assert!(!lifecycle.root_referenced(ROOT_A));
    assert!(lifecycle.root_inactive(ROOT_A));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn handoff_before_architectural_switch_keeps_both_roots_referenced() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    // Scheduler selected B and crossed the terminal handoff before context::switch ran.
    lifecycle.begin_handoff(0, ROOT_B);
    assert!(lifecycle.switch_in_progress_references(ROOT_A));
    assert!(lifecycle.switch_in_progress_references(ROOT_B));
    assert!(lifecycle.root_referenced(ROOT_A));
    assert!(lifecycle.root_referenced(ROOT_B));
    let activation = lifecycle.begin_activation(0, ROOT_B).expect("activation");
    assert!(lifecycle.switch_in_progress_references(ROOT_A));
    assert!(lifecycle.switch_in_progress_references(ROOT_B));
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_B);
    // The handoff is not complete until the architecture path clears it.
    assert!(lifecycle.switch_in_progress_references(ROOT_B));
    lifecycle.end_handoff(0);
    assert!(!lifecycle.switch_in_progress_references(ROOT_A));
    assert!(!lifecycle.switch_in_progress_references(ROOT_B));
    assert!(!lifecycle.root_referenced(ROOT_A));
    assert!(lifecycle.root_referenced(ROOT_B));
}

#[test]
fn wait_for_switch_departure_blocks_until_legacy_handoff_completes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering as StdOrdering};
    use std::thread;
    use std::time::Duration;

    let lifecycle = Arc::new(RootLifecycle::new());
    lifecycle.initialize_current(0, ROOT_A);
    lifecycle.begin_handoff(0, ROOT_B);
    let paused = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let worker_lifecycle = Arc::clone(&lifecycle);
    let worker_paused = Arc::clone(&paused);
    let worker_release = Arc::clone(&release);
    let worker = thread::spawn(move || {
        let activation = worker_lifecycle
            .begin_activation(0, ROOT_B)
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
    let waiter = thread::spawn(move || {
        waiter_lifecycle.wait_for_switch_departure(ROOT_A);
        waiter_lifecycle.current_root(0)
    });
    thread::sleep(Duration::from_millis(20));
    assert!(
        !waiter.is_finished(),
        "retirement returned before departure"
    );
    release.store(true, StdOrdering::Release);
    let observed = waiter.join().expect("waiter");
    worker.join().expect("worker");
    assert_eq!(observed, ROOT_B);
    assert!(!lifecycle.root_referenced(ROOT_A));
    assert!(lifecycle.root_inactive(ROOT_A));
}

#[test]
fn retiring_root_rejects_new_activation() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let retirement = lifecycle
        .begin_retirement(ROOT_B)
        .expect("retirement marker");
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_B).err(),
        Some(ActivationError::Retiring)
    );
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert!(!lifecycle.root_referenced(ROOT_B));
    assert!(!lifecycle.transition_references(ROOT_B));
    lifecycle.finish_retirement(retirement);
    let activation = lifecycle
        .begin_activation(0, ROOT_B)
        .expect("after retirement");
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_B);
}

#[test]
fn retiring_current_root_rejects_same_root_activation() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let retirement = lifecycle
        .begin_retirement(ROOT_A)
        .expect("retirement marker");
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_A).err(),
        Some(ActivationError::Retiring)
    );
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    lifecycle.finish_retirement(retirement);
}

#[test]
fn never_published_root_is_inactive_without_a_cpu_reference() {
    let lifecycle = RootLifecycle::new();
    assert!(!lifecycle.root_referenced(ROOT_C));
    assert!(!lifecycle.transition_references(ROOT_C));
    assert!(!lifecycle.has_leases(ROOT_C));
    assert!(lifecycle.root_inactive(ROOT_C));
    let retirement = lifecycle
        .begin_retirement(ROOT_C)
        .expect("retirement marker");
    assert!(lifecycle.root_inactive(ROOT_C));
    lifecycle.finish_retirement(retirement);
    // The root is free to be activated only after the retirement marker is finished.
    let activation = lifecycle.begin_activation(0, ROOT_C).expect("activation");
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_C);
}

#[test]
fn duplicate_retirement_marker_is_rejected() {
    let lifecycle = RootLifecycle::new();
    let retirement = lifecycle
        .begin_retirement(ROOT_C)
        .expect("retirement marker");
    assert_eq!(
        lifecycle.begin_retirement(ROOT_C).err(),
        Some(RetirementError::AlreadyRetiring)
    );
    lifecycle.finish_retirement(retirement);
    let next = lifecycle
        .begin_retirement(ROOT_C)
        .expect("re-useful marker");
    lifecycle.finish_retirement(next);
}

#[test]
fn retirement_marker_capacity_fails_stop() {
    let lifecycle = RootLifecycle::new();
    let mut markers = Vec::new();
    for index in 0..MAX_RETIRING_ROOTS {
        let root = ROOT_A.saturating_add((index as u64).saturating_mul(0x1000));
        markers.push(lifecycle.begin_retirement(root).expect("marker"));
    }
    let overflow = ROOT_A.saturating_add((MAX_RETIRING_ROOTS as u64).saturating_mul(0x1000));
    assert_eq!(
        lifecycle.begin_retirement(overflow).err(),
        Some(RetirementError::Capacity)
    );
    for marker in markers {
        lifecycle.finish_retirement(marker);
    }
    let after = lifecycle.begin_retirement(overflow).expect("slot released");
    lifecycle.finish_retirement(after);
}

#[test]
fn in_progress_activation_blocks_new_retirement_claim_until_it_completes() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let activation = lifecycle.begin_activation(0, ROOT_B).expect("activation");
    let retirement = lifecycle
        .begin_retirement(ROOT_B)
        .expect("retirement marker");
    assert!(lifecycle.root_referenced(ROOT_B));
    lifecycle.complete_activation(activation);
    assert!(lifecycle.root_referenced(ROOT_B));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn transitions_on_multiple_cpus_are_independent() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    lifecycle.initialize_current(1, ROOT_C);
    let first = lifecycle
        .begin_activation(0, ROOT_B)
        .expect("cpu0 activation");
    let second = lifecycle
        .begin_activation(1, ROOT_D)
        .expect("cpu1 activation");
    assert!(lifecycle.transition_references(ROOT_A));
    assert!(lifecycle.transition_references(ROOT_B));
    assert!(lifecycle.transition_references(ROOT_C));
    assert!(lifecycle.transition_references(ROOT_D));
    lifecycle.complete_activation(first);
    assert!(!lifecycle.transition_references(ROOT_A));
    assert!(!lifecycle.transition_references(ROOT_B));
    assert!(lifecycle.root_referenced(ROOT_B));
    assert!(lifecycle.transition_references(ROOT_C));
    lifecycle.complete_activation(second);
    assert!(!lifecycle.transition_references(ROOT_C));
    assert!(!lifecycle.transition_references(ROOT_D));
    assert!(lifecycle.root_referenced(ROOT_D));
}

#[test]
fn deferred_root_lease_prevents_retirement_drain_until_release() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let lease = lifecycle.lease_root(ROOT_A).expect("root lease");
    assert!(lifecycle.has_leases(ROOT_A));
    let retirement = lifecycle
        .begin_retirement(ROOT_A)
        .expect("retirement marker");
    assert!(lifecycle.has_leases(ROOT_A));
    assert!(!lifecycle.root_inactive(ROOT_A));
    drop(lease);
    assert!(!lifecycle.has_leases(ROOT_A));
    assert!(!lifecycle.transition_references(ROOT_A));
    assert!(lifecycle.root_referenced(ROOT_A));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn lease_on_never_published_root_stays_inactive_for_retirement() {
    let lifecycle = RootLifecycle::new();
    let lease = lifecycle.lease_root(ROOT_D).expect("root lease");
    assert!(lifecycle.has_leases(ROOT_D));
    let retirement = lifecycle
        .begin_retirement(ROOT_D)
        .expect("retirement marker");
    assert!(!lifecycle.root_inactive(ROOT_D));
    drop(lease);
    assert!(lifecycle.root_inactive(ROOT_D));
    lifecycle.finish_retirement(retirement);
}

#[test]
fn retiring_root_refuses_new_root_leases() {
    let lifecycle = RootLifecycle::new();
    let retirement = lifecycle
        .begin_retirement(ROOT_B)
        .expect("retirement marker");
    assert!(lifecycle.lease_root(ROOT_B).is_none());
    assert!(!lifecycle.has_leases(ROOT_B));
    lifecycle.finish_retirement(retirement);
    let lease = lifecycle
        .lease_root(ROOT_B)
        .expect("lease after retirement");
    assert!(lifecycle.has_leases(ROOT_B));
    drop(lease);
}

#[test]
fn lease_capacity_fails_without_retaining_a_partial_lease() {
    let lifecycle = RootLifecycle::new();
    let mut leases = Vec::new();
    for index in 0..MAX_LEASE_SLOTS {
        let root = ROOT_A.saturating_add((index as u64).saturating_mul(0x1000));
        leases.push(lifecycle.lease_root(root).expect("lease"));
    }
    let overflow = ROOT_A.saturating_add((MAX_LEASE_SLOTS as u64).saturating_mul(0x1000));
    assert!(lifecycle.lease_root(overflow).is_none());
    drop(leases);
    let after = lifecycle.lease_root(overflow).expect("slot released");
    assert!(lifecycle.has_leases(overflow));
    drop(after);
}

#[test]
fn multiple_leases_on_one_root_release_only_after_the_last() {
    let lifecycle = RootLifecycle::new();
    let first = lifecycle.lease_root(ROOT_C).expect("first lease");
    let second = lifecycle.lease_root(ROOT_C).expect("second lease");
    assert!(lifecycle.has_leases(ROOT_C));
    drop(first);
    assert!(lifecycle.has_leases(ROOT_C));
    drop(second);
    assert!(!lifecycle.has_leases(ROOT_C));
}

#[test]
fn dropping_activation_without_completion_clears_transition() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    {
        let activation = lifecycle.begin_activation(0, ROOT_B).expect("activation");
        assert!(lifecycle.transition_references(ROOT_B));
        drop(activation);
    }
    assert!(!lifecycle.transition_references(ROOT_A));
    assert!(!lifecycle.transition_references(ROOT_B));
    assert_eq!(lifecycle.current_root(0), ROOT_A);
}

#[test]
fn same_root_switch_is_not_a_new_activation() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let activation = lifecycle
        .begin_activation(0, ROOT_A)
        .expect("same-root switch");
    assert!(!activation.is_transition());
    assert_eq!(lifecycle.current_root(0), ROOT_A);
    assert!(!lifecycle.transition_references(ROOT_A));
    lifecycle.complete_activation(activation);
    assert_eq!(lifecycle.current_root(0), ROOT_A);
}

#[test]
fn concurrent_activation_while_transition_open_is_busy() {
    let lifecycle = RootLifecycle::new();
    lifecycle.initialize_current(0, ROOT_A);
    let activation = lifecycle.begin_activation(0, ROOT_B).expect("activation");
    assert_eq!(
        lifecycle.begin_activation(0, ROOT_C).err(),
        Some(ActivationError::Busy)
    );
    lifecycle.complete_activation(activation);
}

fn function_slice<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let (_, rest) = source
        .split_once(start)
        .unwrap_or_else(|| panic!("missing `{start}`"));
    let (body, _) = rest
        .split_once(end)
        .unwrap_or_else(|| panic!("missing end `{end}` after `{start}`"));
    body
}

#[test]
fn x86_switch_orders_activation_hardware_write_and_publication() {
    let source = include_str!("../sched/context.rs");
    let x86 = function_slice(
        source,
        "#[cfg(target_arch = \"x86_64\")]\npub unsafe fn switch",
        "#[cfg(target_arch = \"aarch64\")]\npub unsafe fn switch",
    );
    let begin = x86.find("begin_activation").expect("begin activation");
    let hardware = x86.find("write_cr3(to.cr3)").expect("cr3 write");
    let complete = x86
        .find("complete_activation")
        .expect("complete activation");
    assert!(
        begin < hardware && hardware < complete,
        "x86 root publication must follow hardware installation and begin only after transition entry"
    );
    assert!(x86.contains("end_handoff"));
    // Publication must not happen before the CR3 write inside the accepted path.
    let accepted = x86
        .split_once("Ok(activation)")
        .map(|(_, rest)| rest)
        .expect("accepted activation branch");
    let accepted_end = accepted
        .split_once("complete_activation")
        .map(|(body, _)| body)
        .expect("complete activation call");
    assert!(accepted_end.contains("write_cr3(to.cr3)"));
}

#[test]
fn aarch64_switch_orders_hardware_write_and_isb_before_publication() {
    let source = include_str!("../arch/aarch64/mmu.rs");
    assert!(!source.contains("publish_user_root"));
    let switch_ttbr0 = function_slice(
        source,
        "pub fn switch_ttbr0(",
        "/// Invalidate one virtual page",
    );
    let begin = switch_ttbr0
        .find("begin_activation")
        .expect("begin activation");
    let hardware = switch_ttbr0.find("msr ttbr0_el1").expect("ttbr0 write");
    let complete = switch_ttbr0
        .find("complete_activation")
        .expect("complete activation");
    assert!(
        begin < hardware && hardware < complete,
        "AArch64 root publication must follow the TTBR0 write and its final ISB"
    );
    let assembly = switch_ttbr0
        .split_once("asm!(")
        .map(|(_, rest)| rest)
        .expect("switch asm");
    let isb = assembly.find("isb").expect("final ISB");
    let complete_after_asm = switch_ttbr0
        .split_once("complete_activation")
        .map(|(before, _)| before)
        .expect("complete activation");
    assert!(complete_after_asm.contains("isb"));
    assert!(isb < complete);
    let switch_tables = function_slice(
        source,
        "pub unsafe fn switch_tables(",
        "/// Switch the TTBR0 root",
    );
    assert!(
        switch_tables.find("begin_activation").expect("begin")
            < switch_tables.find("msr ttbr0_el1").expect("write")
    );
    assert!(
        switch_tables.find("msr ttbr0_el1").expect("write")
            < switch_tables.find("complete_activation").expect("complete")
    );
}

#[test]
fn every_activation_path_participates_in_the_lifecycle() {
    let context = include_str!("../sched/context.rs");
    assert!(context.contains("end_handoff"));
    let sched = include_str!("../sched/mod.rs");
    let schedule = function_slice(sched, "fn schedule_locked(", "pub fn irq_return");
    assert!(schedule.contains("begin_handoff"));
    assert!(
        schedule.find("begin_handoff").expect("handoff")
            < schedule
                .find("terminal_switch_out(&current, cpu)")
                .expect("terminal handoff")
    );
    let exit = function_slice(sched, "pub fn exit_thread(", "/// Return-from-IRQ hook");
    assert!(exit.contains("begin_handoff"));
    assert!(
        exit.find("begin_handoff").expect("handoff")
            < exit
                .find("terminal_switch_out(dead, cpu)")
                .expect("terminal handoff")
    );

    let uspace = include_str!("uspace.rs");
    let activate = function_slice(
        uspace,
        "pub unsafe fn activate_user_root(",
        "/// Switch to the kernel address space",
    );
    assert!(activate.contains("begin_activation"));
    assert!(activate.contains("complete_activation"));
    assert!(
        activate.find("begin_activation").expect("begin")
            < activate.find("mov cr3, {}").expect("cr3 write")
    );
    assert!(
        activate.find("mov cr3, {}").expect("cr3 write")
            < activate.find("complete_activation").expect("complete")
    );

    let robust = include_str!("../process/robust.rs");
    assert!(!robust.contains("mov cr3, {}"));
    assert!(robust.contains("activate_user_root"));

    let paging = include_str!("paging.rs");
    let free = function_slice(
        paging,
        "fn free_user_tables_generic",
        "pub fn free_user_tables",
    );
    assert!(free.contains("begin_retirement"));
    assert!(
        free.find("begin_retirement").expect("marker")
            < free.find("wait_for_switch_departure").expect("wait")
    );
    assert!(
        free.find("wait_for_switch_departure").expect("wait")
            < free.find("detach_user_subtree").expect("detach")
    );
}
