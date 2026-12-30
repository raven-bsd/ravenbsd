// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for temporary root activation through the borrowing and publication protocol.
//!
//! The production module is architecture-neutral: hardware installation is supplied as switch
//! callbacks that publish through the lifecycle exactly like the architecture activation path.
//! These tests prove issuer binding, retirement intent with already-admitted borrowers,
//! restoration/recovery containment, and failure-path lifetime protection.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::super::root_lifecycle::{RootIncarnation, RootLifecycle};
use super::*;

const ROOT_A: u64 = 0x0000_0000_0100_0000;
const ROOT_B: u64 = 0x0000_0000_0200_0000;
const ROOT_C: u64 = 0x0000_0000_0300_0000;

fn setup_ab() -> (RootLifecycle, RootIncarnation, RootIncarnation) {
    let lifecycle = RootLifecycle::new();
    let a = lifecycle.register_root(ROOT_A).expect("register A");
    let b = lifecycle.register_root(ROOT_B).expect("register B");
    assert!(lifecycle.initialize_current(0, ROOT_A, a));
    (lifecycle, a, b)
}

fn activate_with_borrow(
    lifecycle: &RootLifecycle,
    cpu: usize,
    root: u64,
    incarnation: RootIncarnation,
    borrow: &RootBorrow<'_>,
) -> bool {
    let Ok(activation) = lifecycle.begin_borrowed_activation(cpu, root, incarnation, borrow) else {
        return false;
    };
    lifecycle.complete_activation(activation);
    true
}

#[test]
fn same_root_temporary_use_does_not_switch_or_pause() {
    let (lifecycle, a, _b) = setup_ab();
    let switches = RefCell::new(Vec::new());
    let stages = RefCell::new(Vec::new());
    let target = lifecycle.borrow_root(ROOT_A, a).expect("target borrow");
    assert_eq!(lifecycle.borrow_count(a), 1);
    let outcome = run_temporary_root(
        &lifecycle,
        0,
        target,
        0,
        |root, incarnation, _asid, _borrow| {
            switches.borrow_mut().push((root, incarnation));
            false
        },
        |root, incarnation, _asid, _borrow| {
            switches.borrow_mut().push((root, incarnation));
            false
        },
        || true,
        |stage, _cpu| stages.borrow_mut().push(stage),
        || unreachable!(),
        || 41,
    );
    match outcome {
        TemporaryRootOutcome::Completed {
            result,
            transitioned,
        } => {
            assert_eq!(result, 41);
            assert!(!transitioned);
        }
        TemporaryRootOutcome::Refused => panic!("same-root temporary use was refused"),
        TemporaryRootOutcome::RestoreFailed => panic!("same-root temporary use failed restore"),
    }
    assert!(switches.borrow().is_empty());
    assert!(stages.borrow().is_empty());
    assert_eq!(lifecycle.borrow_count(a), 0);
    assert_eq!(lifecycle.current_binding(0), Some((ROOT_A, a)));
    assert!(lifecycle.begin_retirement(ROOT_A, a).is_ok());
}

#[test]
fn transition_borrows_both_roots_publishes_each_boundary_and_restores_saved() {
    let (lifecycle, a, b) = setup_ab();
    let switches = RefCell::new(Vec::new());
    let observations = RefCell::new(Vec::new());
    let target = lifecycle.borrow_root(ROOT_B, b).expect("target borrow");
    assert_eq!(lifecycle.borrow_count(b), 1);
    let outcome = run_temporary_root(
        &lifecycle,
        0,
        target,
        0,
        |root, incarnation, _asid, borrow| {
            switches.borrow_mut().push((root, incarnation));
            activate_with_borrow(&lifecycle, 0, root, incarnation, borrow)
        },
        |root, incarnation, _asid, borrow| {
            switches.borrow_mut().push((root, incarnation));
            activate_with_borrow(&lifecycle, 0, root, incarnation, borrow)
        },
        || true,
        |stage, cpu| {
            observations.borrow_mut().push((
                stage,
                cpu,
                lifecycle.current_root(0),
                lifecycle.root_target_mask(ROOT_A),
                lifecycle.root_target_mask(ROOT_B),
                lifecycle.borrow_count(a),
                lifecycle.borrow_count(b),
            ));
        },
        || unreachable!(),
        || {
            assert_eq!(lifecycle.current_binding(0), Some((ROOT_B, b)));
            assert_eq!(lifecycle.root_target_mask(ROOT_B) & 1, 1);
            assert_eq!(lifecycle.root_target_mask(ROOT_A) & 1, 0);
            "walked"
        },
    );
    match outcome {
        TemporaryRootOutcome::Completed {
            result,
            transitioned,
        } => {
            assert_eq!(result, "walked");
            assert!(transitioned);
        }
        TemporaryRootOutcome::Refused => panic!("temporary transition was refused"),
        TemporaryRootOutcome::RestoreFailed => panic!("temporary transition failed restore"),
    }
    assert_eq!(switches.borrow().as_slice(), &[(ROOT_B, b), (ROOT_A, a)]);
    let observed = observations.borrow();
    assert_eq!(
        observed.iter().map(|entry| entry.0).collect::<Vec<_>>(),
        vec![
            TemporaryRootStage::BeforeActivation,
            TemporaryRootStage::AfterActivation,
            TemporaryRootStage::BeforeRestore,
            TemporaryRootStage::AfterRestore,
        ]
    );
    // Before activation the target is borrowed but not installed or in the hardware target mask.
    let before = observed.first().expect("before activation observation");
    assert_eq!((before.1, before.2), (0, ROOT_A));
    assert_eq!((before.3 & 1, before.4 & 1), (1, 0));
    assert_eq!((before.5, before.6), (1, 1));
    // After activation the temporary root is published for shootdown targeting.
    let active = observed.get(1).expect("after activation observation");
    assert_eq!((active.1, active.2), (0, ROOT_B));
    assert_eq!((active.3 & 1, active.4 & 1), (0, 1));
    assert_eq!((active.5, active.6), (1, 1));
    // Before restore both roots remain borrowed and the target stays targeted.
    let restoring = observed.get(2).expect("before restore observation");
    assert_eq!((restoring.1, restoring.2), (0, ROOT_B));
    assert_eq!((restoring.3 & 1, restoring.4 & 1), (0, 1));
    assert_eq!((restoring.5, restoring.6), (1, 1));
    // After restore the hardware root is back on the saved root while both borrows are still
    // live until the protocol guard returns.
    let restored = observed.get(3).expect("after restore observation");
    assert_eq!((restored.1, restored.2), (0, ROOT_A));
    assert_eq!((restored.3 & 1, restored.4 & 1), (1, 0));
    assert_eq!((restored.5, restored.6), (1, 1));
    drop(observed);
    assert_eq!(lifecycle.borrow_count(a), 0);
    assert_eq!(lifecycle.borrow_count(b), 0);
    assert_eq!(lifecycle.current_binding(0), Some((ROOT_A, a)));
}

#[test]
fn admitted_borrower_installs_and_restores_during_retirement_intent() {
    let (lifecycle, a, b) = setup_ab();
    let target = lifecycle.borrow_root(ROOT_B, b).expect("target borrow");
    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("destruction intent admitted while borrowed");
    assert!(retirement.had_borrows());
    assert!(lifecycle.is_retiring(b));
    assert!(lifecycle.borrow_root(ROOT_B, b).is_none());
    let outcome = run_temporary_root(
        &lifecycle,
        0,
        target,
        0,
        |root, incarnation, _asid, borrow| {
            activate_with_borrow(&lifecycle, 0, root, incarnation, borrow)
        },
        |root, incarnation, _asid, borrow| {
            activate_with_borrow(&lifecycle, 0, root, incarnation, borrow)
        },
        || true,
        |stage, _cpu| {
            if stage == TemporaryRootStage::AfterActivation {
                assert!(lifecycle.is_retiring(b));
                assert!(lifecycle.borrow_root(ROOT_B, b).is_none());
                assert_eq!(lifecycle.current_binding(0), Some((ROOT_B, b)));
            }
        },
        || unreachable!(),
        || 7,
    );
    assert!(matches!(
        outcome,
        TemporaryRootOutcome::Completed {
            result: 7,
            transitioned: true
        }
    ));
    assert_eq!(lifecycle.borrow_count(a), 0);
    assert_eq!(lifecycle.borrow_count(b), 0);
    retirement.wait_for_deferred_reclamation();
    assert!(lifecycle.root_inactive(b));
    lifecycle.finish_retirement(retirement);
    assert_eq!(
        lifecycle.begin_retirement(ROOT_B, b).err(),
        Some(super::super::root_lifecycle::RetirementError::Stale)
    );
}

#[test]
fn refused_target_activation_runs_no_function_and_releases_all_borrows() {
    let (lifecycle, a, b) = setup_ab();
    let target = lifecycle.borrow_root(ROOT_B, b).expect("target borrow");
    let stages = RefCell::new(Vec::new());
    let calls = RefCell::new(0u32);
    let outcome = run_temporary_root(
        &lifecycle,
        0,
        target,
        0,
        |_root, _incarnation, _asid, _borrow| false,
        |_root, _incarnation, _asid, _borrow| false,
        || true,
        |stage, _cpu| stages.borrow_mut().push(stage),
        || unreachable!(),
        || {
            *calls.borrow_mut() += 1;
            1
        },
    );
    assert!(matches!(outcome, TemporaryRootOutcome::Refused));
    assert_eq!(*calls.borrow(), 0);
    assert_eq!(
        stages.borrow().as_slice(),
        &[TemporaryRootStage::BeforeActivation]
    );
    assert_eq!(lifecycle.current_binding(0), Some((ROOT_A, a)));
    assert_eq!(lifecycle.borrow_count(a), 0);
    assert_eq!(lifecycle.borrow_count(b), 0);
    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("refused target is not left borrowed");
    lifecycle.finish_retirement(retirement);
}

#[test]
fn foreign_registry_borrow_is_refused_before_same_root_shortcut_or_switch() {
    let first = RootLifecycle::new();
    let a1 = first.register_root(ROOT_A).expect("first A");
    assert!(first.initialize_current(0, ROOT_A, a1));
    let second = RootLifecycle::new();
    let a2 = second.register_root(ROOT_A).expect("second A");
    assert_eq!(a1, a2, "matching slot/generation encodings are deliberate");
    let foreign = second.borrow_root(ROOT_A, a2).expect("foreign borrow");
    assert_eq!(second.borrow_count(a2), 1);
    let switches = RefCell::new(0u32);
    let stages = RefCell::new(0u32);
    let functions = RefCell::new(0u32);
    let outcome = run_temporary_root(
        &first,
        0,
        foreign,
        0,
        |_root, _incarnation, _asid, _borrow| {
            *switches.borrow_mut() += 1;
            false
        },
        |_root, _incarnation, _asid, _borrow| {
            *switches.borrow_mut() += 1;
            false
        },
        || unreachable!("foreign borrow must not recover"),
        |_stage, _cpu| *stages.borrow_mut() += 1,
        || unreachable!(),
        || {
            *functions.borrow_mut() += 1;
            1
        },
    );
    assert!(matches!(outcome, TemporaryRootOutcome::Refused));
    assert_eq!(*switches.borrow(), 0);
    assert_eq!(*stages.borrow(), 0);
    assert_eq!(*functions.borrow(), 0);
    assert_eq!(first.current_binding(0), Some((ROOT_A, a1)));
    assert_eq!(first.borrow_count(a1), 0);
    assert_eq!(second.borrow_count(a2), 0);
}

#[test]
fn failed_restore_recovers_a_safe_root_before_releasing_borrows() {
    let (lifecycle, a, b) = setup_ab();
    let c = lifecycle.register_root(ROOT_C).expect("register C");
    let target = lifecycle.borrow_root(ROOT_B, b).expect("target borrow");
    let stages = RefCell::new(Vec::new());
    let calls = RefCell::new(0u32);
    let recovered = RefCell::new(false);
    let outcome = run_temporary_root(
        &lifecycle,
        0,
        target,
        0,
        |root, incarnation, _asid, borrow| {
            activate_with_borrow(&lifecycle, 0, root, incarnation, borrow)
        },
        |_root, _incarnation, _asid, _borrow| false,
        || {
            assert_eq!(
                lifecycle.current_binding(0),
                Some((ROOT_B, b)),
                "recovery begins with the target still installed"
            );
            assert_eq!(lifecycle.borrow_count(a), 1);
            assert_eq!(lifecycle.borrow_count(b), 1);
            let activation = lifecycle
                .begin_activation(0, ROOT_C, c)
                .expect("recover known safe root");
            lifecycle.complete_activation(activation);
            *recovered.borrow_mut() = true;
            true
        },
        |stage, _cpu| stages.borrow_mut().push(stage),
        || unreachable!(),
        || {
            *calls.borrow_mut() += 1;
            9
        },
    );
    assert!(matches!(outcome, TemporaryRootOutcome::RestoreFailed));
    assert_eq!(*calls.borrow(), 1);
    assert!(*recovered.borrow());
    assert_eq!(
        stages.borrow().as_slice(),
        &[
            TemporaryRootStage::BeforeActivation,
            TemporaryRootStage::AfterActivation,
            TemporaryRootStage::BeforeRestore,
        ]
    );
    assert_eq!(
        lifecycle.current_binding(0),
        Some((ROOT_C, c)),
        "borrows may only drop after a known safe root is published"
    );
    assert_eq!(lifecycle.borrow_count(a), 0);
    assert_eq!(lifecycle.borrow_count(b), 0);
    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("failed target is quiescent after recovery");
    lifecycle.finish_retirement(retirement);
}

#[test]
fn failed_restore_without_recovery_retains_borrows_through_terminal_containment() {
    let (lifecycle, a, b) = setup_ab();
    let target = lifecycle.borrow_root(ROOT_B, b).expect("target borrow");
    let fatal_seen = RefCell::new(false);
    let result = catch_unwind(AssertUnwindSafe(|| {
        run_temporary_root(
            &lifecycle,
            0,
            target,
            0,
            |root, incarnation, _asid, borrow| {
                activate_with_borrow(&lifecycle, 0, root, incarnation, borrow)
            },
            |_root, _incarnation, _asid, _borrow| false,
            || false,
            |_stage, _cpu| {},
            || {
                *fatal_seen.borrow_mut() = true;
                assert_eq!(
                    lifecycle.current_binding(0),
                    Some((ROOT_B, b)),
                    "target remains installed at terminal containment"
                );
                assert_eq!(
                    lifecycle.borrow_count(a),
                    1,
                    "saved root remains protected at terminal containment"
                );
                assert_eq!(
                    lifecycle.borrow_count(b),
                    1,
                    "target root remains protected at terminal containment"
                );
                panic!("terminal containment reached");
            },
            || 9,
        )
    }));
    assert!(
        result.is_err(),
        "fatal containment must not return normally"
    );
    assert!(*fatal_seen.borrow());
}

#[test]
fn production_paths_use_deferred_reclamation_data_pins_and_borrowed_protocol() {
    let robust = include_str!("../process/robust.rs");
    assert!(robust.contains("ROOT_LIFECYCLE.borrow_root("));
    assert!(robust.contains("with_borrowed_user_root"));
    assert!(robust.contains("futex_identity_snapshot("));
    assert!(robust.contains("wake_resolved("));
    assert!(robust.contains("has_process_entries("));
    assert!(robust.contains("backing_lifecycle()"));
    assert!(robust.contains("pin_current_key("));
    assert!(robust.contains("FutexKeyPin"));
    assert_eq!(robust.matches("bind_detached_futex_word(").count(), 2);
    assert!(robust.contains("Publication precedes the retirement marker"));
    assert!(robust.contains("fn bind_word("));
    assert!(robust.contains("fn commit_word("));
    assert!(robust.contains("fn owner_died_and_wake("));
    assert!(!robust.contains("write_u32_and_wake"));
    assert_eq!(robust.matches("walk_entry(&walker").count(), 2);
    assert!(!robust.contains("mov cr3"));
    assert!(!robust.contains("ttbr0_el1"));
    let aspace = include_str!("aspace.rs");
    assert!(aspace.contains("retire_with("));
    assert!(aspace.contains("retire_address_space_pending("));
    let uspace = include_str!("uspace.rs");
    assert!(uspace.contains("pub(crate) fn with_borrowed_user_root"));
    assert!(uspace.contains("temporary_root::run_temporary_root("));
    assert!(uspace.contains("fn reclaim("));
    assert!(uspace.contains("aspace.retire_with("));
    assert!(uspace.contains("claim_mapping_pin("));
    assert!(uspace.contains("release_mapping_pin("));
    assert!(uspace.contains("fn drop_empty_storage("));
    assert!(uspace.contains("if switch_to_kernel && !try_activate_kernel_space()"));
    assert!(!uspace.contains("core::mem::forget(self)"));
    assert!(!uspace.contains("BORROWED_SPACE_RETENTIONS"));
    assert!(uspace.contains("has_borrowed_mapping()"));
    assert!(uspace.contains("futex_identity_snapshot"));
    assert!(uspace.contains("pin_futex_key"));
    assert!(uspace.contains("FutexKeyPin"));
    assert!(uspace.contains("DETACHED_FUTEX_IDENTITIES"));
    assert!(uspace.contains("bind_detached_futex_word"));
    assert!(uspace.contains("commit_detached_futex_word"));
    assert!(uspace.contains("FutexWordBinding"));
    assert!(uspace.contains("CONTAINED_BACKINGS"));
    assert!(uspace.contains("is_contained_backing_id"));
    assert!(uspace.contains("ensure_containment_protection"));
    assert!(uspace.contains("reclaim_with_retirement"));
    assert!(uspace.contains("fn contain_failed_reclaim"));
    assert!(uspace.contains("retry_quarantined_destruction"));
    assert!(uspace.contains("if self.reclaim(false)"));
    assert!(uspace.contains("activate_borrowed_user_root"));
    assert!(uspace.contains("begin_borrowed_activation"));
    assert!(!uspace.contains("core::mem::forget(vmas)"));
    let sched = include_str!("../sched/mod.rs");
    assert!(sched.contains("pub(crate) fn spawn_selftest_kernel_on_root("));
    assert!(sched.contains("root: crate::memory::selftest_roots::SelftestRoot"));
    assert!(sched.contains("release_root_lease()"));
    assert!(!sched.contains("pub(crate) fn spawn_kernel_on_root("));
    let selftest_roots = include_str!("selftest_roots.rs");
    assert!(selftest_roots.contains("pub(crate) struct SelftestRoot"));
    assert!(selftest_roots.contains("fn from_lease(lease: RootLease<'static>)"));
    assert!(!selftest_roots.contains("pub(crate) fn from_lease"));
    assert!(selftest_roots.contains("pub(in crate::memory) fn spawn_on_root("));
    let thread = include_str!("../sched/thread.rs");
    assert!(thread.contains("root_lease: Mutex<Option<RootLease<'static>>>"));
    assert!(thread.contains("pub(crate) fn release_root_lease("));
    let lifecycle = include_str!("root_lifecycle.rs");
    assert!(lifecycle.contains("pub struct RootBorrow<'a>"));
    assert!(lifecycle.contains("had_borrows"));
    assert!(lifecycle.contains("begin_borrowed_activation"));
    assert!(lifecycle.contains("wait_for_borrow_drain"));
    assert!(lifecycle.contains("borrows: AtomicU32"));
    assert!(!lifecycle.contains("fn resume_retirement"));
    assert!(!lifecycle.contains("RetirementError::Borrowed"));
    let temporary = include_str!("temporary_root.rs");
    assert!(temporary.contains("issued_by("));
    assert!(temporary.contains("recover()"));
    assert!(temporary.contains("fatal()"));
    assert!(temporary.contains("RestoreFailed"));
    let handle = include_str!("../process/handle.rs");
    assert!(handle.contains("borrowed_mappings: MappingPin"));
    assert!(handle.contains("borrowed_mapping_pin"));
    assert!(handle.contains("has_borrowed_mapping"));
    assert!(robust.contains("register_for_selftest"));
}
