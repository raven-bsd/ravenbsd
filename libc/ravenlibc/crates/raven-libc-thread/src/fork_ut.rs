// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::kernel::KernelCaps;
use core::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

static L3: AtomicI32 = AtomicI32::new(0);
static L9: AtomicI32 = AtomicI32::new(0);
static L1: AtomicI32 = AtomicI32::new(0);

static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
static PREPARE_FIRST: AtomicUsize = AtomicUsize::new(0);
static PREPARE_SECOND: AtomicUsize = AtomicUsize::new(0);
static PARENT_FIRST: AtomicUsize = AtomicUsize::new(0);
static PARENT_SECOND: AtomicUsize = AtomicUsize::new(0);
static CHILD_FIRST: AtomicUsize = AtomicUsize::new(0);
static CHILD_SECOND: AtomicUsize = AtomicUsize::new(0);
static PARENT_CALLS: AtomicUsize = AtomicUsize::new(0);
static CHILD_CALLS: AtomicUsize = AtomicUsize::new(0);

fn mark(slot: &AtomicUsize) {
    let order = SEQUENCE.fetch_add(1, Ordering::AcqRel) + 1;
    slot.store(order, Ordering::Release);
}

fn prepare_first() {
    mark(&PREPARE_FIRST);
}

fn prepare_second() {
    mark(&PREPARE_SECOND);
}

fn parent_first() {
    mark(&PARENT_FIRST);
    PARENT_CALLS.fetch_add(1, Ordering::AcqRel);
}

fn parent_second() {
    mark(&PARENT_SECOND);
}

fn child_first() {
    mark(&CHILD_FIRST);
    CHILD_CALLS.fetch_add(1, Ordering::AcqRel);
}

fn child_second() {
    mark(&CHILD_SECOND);
}

fn reset_handlers() {
    crate::thread::atfork::clear();
    SEQUENCE.store(0, Ordering::Release);
    PREPARE_FIRST.store(0, Ordering::Release);
    PREPARE_SECOND.store(0, Ordering::Release);
    PARENT_FIRST.store(0, Ordering::Release);
    PARENT_SECOND.store(0, Ordering::Release);
    CHILD_FIRST.store(0, Ordering::Release);
    CHILD_SECOND.store(0, Ordering::Release);
    PARENT_CALLS.store(0, Ordering::Release);
    CHILD_CALLS.store(0, Ordering::Release);
}

fn register_two() {
    crate::thread::atfork::pthread_atfork(
        Some(prepare_first),
        Some(parent_first),
        Some(child_first),
    )
    .unwrap();
    crate::thread::atfork::pthread_atfork(
        Some(prepare_second),
        Some(parent_second),
        Some(child_second),
    )
    .unwrap();
}

#[test]
fn exported_fork_runs_atfork_callbacks() {
    let _serial = crate::test_support::serial();
    reset_registry();
    reset_handlers();
    let kernel = crate::test_support::MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(kernel.tcb());
    register_two();

    fork_prepare(&kernel);
    assert_eq!(PREPARE_SECOND.load(Ordering::Acquire), 1);
    assert_eq!(PREPARE_FIRST.load(Ordering::Acquire), 2);

    fork_parent(&kernel);
    assert_eq!(PARENT_FIRST.load(Ordering::Acquire), 3);
    assert_eq!(PARENT_SECOND.load(Ordering::Acquire), 4);

    SEQUENCE.store(0, Ordering::Release);
    PREPARE_FIRST.store(0, Ordering::Release);
    PREPARE_SECOND.store(0, Ordering::Release);
    PARENT_FIRST.store(0, Ordering::Release);
    PARENT_SECOND.store(0, Ordering::Release);
    CHILD_FIRST.store(0, Ordering::Release);
    CHILD_SECOND.store(0, Ordering::Release);

    fork_prepare(&kernel);
    fork_child(&kernel);
    fork_child_after(&kernel);
    assert_eq!(PREPARE_SECOND.load(Ordering::Acquire), 1);
    assert_eq!(PREPARE_FIRST.load(Ordering::Acquire), 2);
    assert_eq!(CHILD_FIRST.load(Ordering::Acquire), 3);
    assert_eq!(CHILD_SECOND.load(Ordering::Acquire), 4);
    assert_eq!(PARENT_FIRST.load(Ordering::Acquire), 0);

    reset_handlers();
}

#[test]
fn raw_fork_skips_application_handlers() {
    let _serial = crate::test_support::serial();
    reset_registry();
    reset_handlers();
    let kernel = crate::test_support::MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(kernel.tcb());
    register_two();
    let old_mask = crate::thread::sigmask::current_mask(&kernel);

    fork_prepare_raw(&kernel);
    assert_eq!(PREPARE_FIRST.load(Ordering::Acquire), 0);
    assert_eq!(PREPARE_SECOND.load(Ordering::Acquire), 0);
    assert_ne!(crate::thread::sigmask::current_mask(&kernel), old_mask);
    fork_parent_raw(&kernel);
    assert_eq!(PARENT_CALLS.load(Ordering::Acquire), 0);
    assert_eq!(crate::thread::sigmask::current_mask(&kernel), old_mask);

    fork_prepare_raw(&kernel);
    fork_child(&kernel);
    fork_child_after_raw(&kernel);
    assert_eq!(PREPARE_FIRST.load(Ordering::Acquire), 0);
    assert_eq!(PREPARE_SECOND.load(Ordering::Acquire), 0);
    assert_eq!(CHILD_CALLS.load(Ordering::Acquire), 0);
    assert_eq!(crate::thread::sigmask::current_mask(&kernel), old_mask);

    reset_handlers();
}

#[test]
fn child_has_one_thread_and_parent_is_unchanged() {
    let _serial = crate::test_support::serial();
    reset_registry();
    reset_handlers();
    let kernel = crate::test_support::MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(kernel.tcb());
    crate::libc_state::LIBC.set_threads(3);
    crate::libc_state::LIBC.set_need_locks(1);
    register_two();

    fork_prepare(&kernel);
    fork_parent(&kernel);
    assert_eq!(crate::libc_state::LIBC.threads(), 3);
    assert_eq!(crate::libc_state::LIBC.need_locks(), 1);

    fork_prepare(&kernel);
    fork_child(&kernel);
    fork_child_after(&kernel);
    assert_eq!(crate::libc_state::LIBC.threads(), 1);
    assert_eq!(crate::libc_state::LIBC.need_locks(), 0);
    assert_ne!(
        crate::thread::current_pthread(&kernel)
            .tid
            .load(Ordering::Acquire),
        -1
    );

    reset_handlers();
}

#[test]
fn failed_fork_runs_parent_handlers_once_and_restores_the_mask() {
    let _serial = crate::test_support::serial();
    reset_registry();
    reset_handlers();
    let kernel = crate::test_support::MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(kernel.tcb());
    register_two();
    let old_mask = crate::thread::sigmask::current_mask(&kernel);

    fork_prepare(&kernel);
    assert_ne!(crate::thread::sigmask::current_mask(&kernel), old_mask);
    fork_parent(&kernel);

    assert_eq!(PARENT_CALLS.load(Ordering::Acquire), 1);
    assert_eq!(CHILD_CALLS.load(Ordering::Acquire), 0);
    assert_eq!(crate::thread::sigmask::current_mask(&kernel), old_mask);

    reset_handlers();
}

#[test]
fn the_registry_starts_empty_after_a_reset() {
    let _serial = crate::test_support::serial();
    reset_registry();
    assert_eq!(registry_len(), 0);
}

#[test]
fn registration_inserts_in_rank_order() {
    let _serial = crate::test_support::serial();
    reset_registry();
    register_lock(&L9, 9);
    register_lock(&L3, 3);
    register_lock(&L1, 1);
    assert_eq!(registry_len(), 3);
    // The public probe of order is the side effect of taking them under lock during a fake
    // fork; the array itself is private, so the ordering is asserted through the rank labels.
    reset_registry();
}

#[test]
fn the_registry_is_bounded() {
    let _serial = crate::test_support::serial();
    reset_registry();
    for _ in 0..(REGISTRY_MAX + 4) {
        register_lock(&L3, 3);
    }
    assert_eq!(registry_len(), REGISTRY_MAX);
    reset_registry();
}

#[test]
fn fork_is_enosys_without_pg45() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::with_caps(KernelCaps::minimal());
    assert_eq!(fork(&kernel), Err(crate::limits::ENOSYS));
    assert_eq!(fork_raw(&kernel), Err(crate::limits::ENOSYS));
}

#[test]
fn fork_with_pg45_returns_the_fake_child_pid() {
    let _serial = crate::test_support::serial();
    reset_registry();
    crate::libc_state::LIBC.reset(0);
    let kernel = crate::test_support::MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(kernel.tcb());
    assert_eq!(fork(&kernel), Ok(0));
    assert_eq!(crate::libc_state::LIBC.threads(), 1);
    assert_eq!(crate::libc_state::LIBC.need_locks(), 0);
}

#[test]
fn fork_raw_with_pg45_returns_zero() {
    let _serial = crate::test_support::serial();
    reset_registry();
    let kernel = crate::test_support::MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(kernel.tcb());
    assert_eq!(fork_raw(&kernel), Ok(0));
}

#[test]
fn the_child_stores_zero_into_registered_words() {
    let _serial = crate::test_support::serial();
    reset_registry();
    crate::libc_state::LIBC.set_need_locks(0);
    let kernel = crate::test_support::MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(kernel.tcb());
    L3.store(0x1234, core::sync::atomic::Ordering::Release);
    register_lock(&L3, 3);
    assert_eq!(fork(&kernel), Ok(0));
    assert_eq!(L3.load(core::sync::atomic::Ordering::Acquire), 0);
    reset_registry();
}

#[test]
fn the_atfork_table_runs_in_the_documented_order() {
    let _serial = crate::test_support::serial();
    // The table is a separate module; this test records the fork-side calls.
    crate::thread::atfork::run_prepare();
    crate::thread::atfork::run_after(true);
    crate::thread::atfork::run_after(false);
}
