// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for temporary root activation through the borrowing and publication protocol.
//!
//! The production module is architecture-neutral: hardware installation is supplied as a switch
//! callback that publishes through the lifecycle exactly like the architecture activation path.
//! These tests prove the temporary protocol borrows both the target and saved roots, publishes
//! every phase through the lifecycle target mask, refuses retirement while borrowed, leaves the
//! saved root restorable, and releases both borrows on every outcome.

use std::cell::RefCell;

use super::super::root_lifecycle::{RetirementError, RootIncarnation, RootLifecycle};
use super::*;

const ROOT_A: u64 = 0x0000_0000_0100_0000;
const ROOT_B: u64 = 0x0000_0000_0200_0000;

fn setup_ab() -> (RootLifecycle, RootIncarnation, RootIncarnation) {
    let lifecycle = RootLifecycle::new();
    let a = lifecycle.register_root(ROOT_A).expect("register A");
    let b = lifecycle.register_root(ROOT_B).expect("register B");
    assert!(lifecycle.initialize_current(0, ROOT_A, a));
    (lifecycle, a, b)
}

fn activate_through_lifecycle(
    lifecycle: &RootLifecycle,
    cpu: usize,
    root: u64,
    incarnation: RootIncarnation,
) -> bool {
    let Ok(activation) = lifecycle.begin_activation(cpu, root, incarnation) else {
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
        |root, incarnation, _asid| {
            switches.borrow_mut().push((root, incarnation));
            activate_through_lifecycle(&lifecycle, 0, root, incarnation)
        },
        |stage, _cpu| stages.borrow_mut().push(stage),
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
        |root, incarnation, _asid| {
            switches.borrow_mut().push((root, incarnation));
            activate_through_lifecycle(&lifecycle, 0, root, incarnation)
        },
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
fn retirement_is_refused_while_borrowed_and_admitted_after_temporary_use() {
    let (lifecycle, _a, b) = setup_ab();
    let target = lifecycle.borrow_root(ROOT_B, b).expect("target borrow");
    let outcome = run_temporary_root(
        &lifecycle,
        0,
        target,
        0,
        |root, incarnation, _asid| activate_through_lifecycle(&lifecycle, 0, root, incarnation),
        |stage, _cpu| {
            if stage == TemporaryRootStage::AfterActivation {
                assert_eq!(
                    lifecycle.begin_retirement(ROOT_B, b).err(),
                    Some(RetirementError::Borrowed),
                    "target root cannot be retired while the temporary activation borrows it"
                );
                assert!(!lifecycle.is_retiring(b));
                assert_eq!(
                    lifecycle.begin_retirement(ROOT_A, _a).err(),
                    Some(RetirementError::Borrowed),
                    "saved root cannot be retired while restoration depends on it"
                );
            }
        },
        || 7,
    );
    assert!(matches!(
        outcome,
        TemporaryRootOutcome::Completed {
            result: 7,
            transitioned: true
        }
    ));
    assert_eq!(lifecycle.borrow_count(b), 0);
    let retirement = lifecycle
        .begin_retirement(ROOT_B, b)
        .expect("target retirement admitted after borrow release");
    lifecycle.finish_retirement(retirement);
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
        |_root, _incarnation, _asid| false,
        |stage, _cpu| stages.borrow_mut().push(stage),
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
fn failed_restore_reports_failure_without_leaving_borrows_or_fake_publication() {
    let (lifecycle, _a, b) = setup_ab();
    let target = lifecycle.borrow_root(ROOT_B, b).expect("target borrow");
    let switches = RefCell::new(0u32);
    let stages = RefCell::new(Vec::new());
    let calls = RefCell::new(0u32);
    let outcome = run_temporary_root(
        &lifecycle,
        0,
        target,
        0,
        |root, incarnation, _asid| {
            *switches.borrow_mut() += 1;
            if *switches.borrow() > 1 {
                return false;
            }
            activate_through_lifecycle(&lifecycle, 0, root, incarnation)
        },
        |stage, _cpu| stages.borrow_mut().push(stage),
        || {
            *calls.borrow_mut() += 1;
            9
        },
    );
    assert!(matches!(outcome, TemporaryRootOutcome::RestoreFailed));
    assert_eq!(*calls.borrow(), 1);
    assert_eq!(
        stages.borrow().as_slice(),
        &[
            TemporaryRootStage::BeforeActivation,
            TemporaryRootStage::AfterActivation,
            TemporaryRootStage::BeforeRestore,
        ]
    );
    assert_eq!(lifecycle.current_binding(0), Some((ROOT_B, b)));
    assert_eq!(lifecycle.borrow_count(b), 0);
    assert_eq!(lifecycle.borrow_count(_a), 0);
}

#[test]
fn production_paths_use_borrowed_temporary_root_and_leased_selftest_spawn() {
    let robust = include_str!("../process/robust.rs");
    assert!(robust.contains("ROOT_LIFECYCLE.borrow_root("));
    assert!(robust.contains("with_borrowed_user_root"));
    assert!(robust.contains("current_binding("));
    assert!(!robust.contains("mov cr3"));
    assert!(!robust.contains("ttbr0_el1"));
    let uspace = include_str!("uspace.rs");
    assert!(uspace.contains("pub(crate) fn with_borrowed_user_root"));
    assert!(uspace.contains("temporary_root::run_temporary_root("));
    assert!(uspace.contains("ROOT_LIFECYCLE.has_borrows("));
    assert!(uspace.contains("BORROWED_SPACE_RETENTIONS"));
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
    assert!(lifecycle.contains("RetirementError::Borrowed"));
    assert!(lifecycle.contains("borrows: AtomicU32"));
    assert!(robust.contains("register_for_selftest"));
}
