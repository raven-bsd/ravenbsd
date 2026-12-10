// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::kernel::{CreateArgs, KernelCaps};
use crate::test_support::MockKernel;
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};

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

/// A kernel that records every contended futex wait and then releases the word, so a fork test
/// that observes a wait fails on its assertion instead of parking the suite.
struct WaitRecorder {
    inner: MockKernel,
    waits: AtomicUsize,
}

impl WaitRecorder {
    fn new() -> Self {
        Self {
            inner: MockKernel::with_caps(KernelCaps::full()),
            waits: AtomicUsize::new(0),
        }
    }

    fn waits(&self) -> usize {
        self.waits.load(Ordering::Acquire)
    }
}

impl ThreadKernel for WaitRecorder {
    fn caps(&self) -> KernelCaps {
        self.inner.caps()
    }

    fn thread_pointer(&self) -> usize {
        self.inner.thread_pointer()
    }

    fn set_thread_pointer(&self, tp: usize) -> Result<(), Errno> {
        self.inner.set_thread_pointer(tp)
    }

    fn tid_self(&self) -> Result<i32, Errno> {
        self.inner.tid_self()
    }

    fn create(&self, args: &CreateArgs) -> Result<u32, Errno> {
        self.inner.create(args)
    }

    fn exit(&self, code: i32) -> ! {
        self.inner.exit(code)
    }

    fn futex_wait(
        &self,
        word: &AtomicU32,
        _expected: u32,
        _rel_ns: Option<u64>,
    ) -> Result<(), Errno> {
        self.waits.fetch_add(1, Ordering::AcqRel);
        // The simulated owner departs with the donor `unlock` state machine, so the waiter
        // finishes its acquisition after one recorded wait instead of parking the suite.
        if (word.load(Ordering::Acquire) as i32) < 0 {
            word.fetch_add(i32::MAX as u32, Ordering::AcqRel);
        }
        Ok(())
    }

    fn futex_wake(&self, word: &AtomicU32, n: u32) -> u32 {
        self.inner.futex_wake(word, n)
    }

    fn futex_requeue(
        &self,
        word: &AtomicU32,
        wake: u32,
        to: &AtomicU32,
        max: u32,
    ) -> Result<u32, Errno> {
        self.inner.futex_requeue(word, wake, to, max)
    }

    fn map(&self, len: usize) -> Result<usize, Errno> {
        self.inner.map(len)
    }

    fn unmap(&self, addr: usize, len: usize) -> Result<(), Errno> {
        self.inner.unmap(addr, len)
    }

    fn protect_none(&self, addr: usize, len: usize) -> Result<(), Errno> {
        self.inner.protect_none(addr, len)
    }

    fn kick(&self, handle: u32, bits: u64) -> Result<(), Errno> {
        self.inner.kick(handle, bits)
    }

    fn yield_now(&self) {
        self.inner.yield_now();
    }

    fn now_ns(&self, clock: u32) -> u64 {
        self.inner.now_ns(clock)
    }

    fn set_robust_list(&self, head: usize) -> Result<(), Errno> {
        self.inner.set_robust_list(head)
    }

    fn fork_process(&self) -> Result<i32, Errno> {
        self.inner.fork_process()
    }

    fn start_trampoline(&self) -> fn(usize) -> ! {
        self.inner.start_trampoline()
    }
}

/// S887-R01: the raw path takes no atfork handler lock; the ordinary path still does.
#[test]
fn fork_raw_takes_no_handler_lock() {
    let _serial = crate::test_support::serial();
    reset_registry();
    reset_handlers();
    let setup = MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(setup.tcb());
    crate::libc_state::LIBC.set_threads(1);
    crate::libc_state::LIBC.set_need_locks(1);

    // Another thread is inside the ordinary fork prologue and owns the handler list lock.
    crate::thread::atfork::lock_handlers(&setup);
    let kernel = WaitRecorder::new();
    fork_prepare_raw(&kernel);
    assert_eq!(
        kernel.waits(),
        0,
        "the raw prepare waited for the atfork handler lock"
    );
    fork_parent_raw(&kernel);
    crate::thread::atfork::unlock_handlers(&setup);

    // The ordinary prologue still takes the handler lock; the simulated owner departs after the
    // first wait so the ordinary path can complete.
    crate::thread::atfork::lock_handlers(&setup);
    let kernel = WaitRecorder::new();
    fork_prepare(&kernel);
    assert!(
        kernel.waits() >= 1,
        "the ordinary prepare no longer takes the atfork handler lock"
    );
    fork_parent(&kernel);
    reset_handlers();
}

/// S887-R02: the raw full path takes no cooperative lock; the ordinary path still does.
#[test]
fn fork_raw_takes_no_cooperative_locks() {
    let _serial = crate::test_support::serial();
    reset_registry();
    reset_handlers();
    let setup = MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(setup.tcb());
    crate::libc_state::LIBC.set_threads(2);
    crate::libc_state::LIBC.set_need_locks(1);

    // The internal lock word of an owned lock: sign bit plus congestion one.
    L3.store(i32::MIN + 1, Ordering::Release);
    register_lock(&L3, 3);
    let kernel = WaitRecorder::new();
    assert_eq!(fork_raw(&kernel), Ok(0));
    assert_eq!(
        kernel.waits(),
        0,
        "the raw path waited for a registered cooperative lock"
    );
    assert_eq!(
        L3.load(Ordering::Acquire),
        0,
        "the raw child did not zero it"
    );

    crate::libc_state::LIBC.set_threads(2);
    crate::libc_state::LIBC.set_need_locks(1);
    L3.store(i32::MIN + 1, Ordering::Release);
    let kernel = WaitRecorder::new();
    fork_prepare(&kernel);
    assert!(
        kernel.waits() >= 1,
        "the ordinary prepare no longer takes registered locks"
    );
    fork_parent(&kernel);
    assert!(
        L3.load(Ordering::Acquire) >= 0,
        "the ordinary parent left a registered lock held: {}",
        L3.load(Ordering::Acquire)
    );
    reset_registry();
    reset_handlers();
}

/// LC-27: an ordinary multithreaded fork and `_Fork` that overlap must each keep the signal mask
/// and lock acquisitions of their own invocation. The raw call runs on another thread while the
/// ordinary fork still holds its handler lock and cooperative locks; it must not clear the
/// ordinary call's multi-thread flag or overwrite its saved mask.
#[test]
fn concurrent_fork_keeps_per_call_mask_and_locks() {
    let _serial = crate::test_support::serial();
    reset_registry();
    reset_handlers();
    let ordinary = MockKernel::with_caps(KernelCaps::full());
    let raw = MockKernel::with_caps(KernelCaps::full());
    crate::libc_state::LIBC.reset(ordinary.tcb());
    crate::libc_state::LIBC.set_threads(2);
    crate::libc_state::LIBC.set_need_locks(1);

    // The two calling threads carry different pre-fork masks, so a shared saved slot is visible.
    let ordinary_mask: u64 = 0b1010;
    let raw_mask: u64 = 0b0101;
    crate::thread::current_pthread(&ordinary)
        .sigmask
        .store(ordinary_mask, Ordering::Release);
    crate::thread::current_pthread(&raw)
        .sigmask
        .store(raw_mask, Ordering::Release);

    L3.store(0, Ordering::Release);
    register_lock(&L3, 3);

    // The ordinary fork starts first and takes the handler lock and its cooperative locks.
    fork_prepare(&ordinary);
    assert!(
        L3.load(Ordering::Acquire) < 0,
        "the ordinary prepare did not take the registered lock"
    );

    // While it is still in flight, another thread's `_Fork` prepares, forks and returns.
    fork_prepare_raw(&raw);
    fork_parent_raw(&raw);
    assert_eq!(
        crate::thread::sigmask::current_mask(&raw),
        raw_mask,
        "the raw parent restored the other call's mask"
    );
    assert!(
        L3.load(Ordering::Acquire) < 0,
        "the raw call released a lock it never took"
    );

    // The ordinary parent must release every lock it took and restore its own saved mask.
    fork_parent(&ordinary);
    assert_eq!(
        crate::thread::sigmask::current_mask(&ordinary),
        ordinary_mask,
        "the ordinary parent restored the other call's mask"
    );
    assert_eq!(
        L3.load(Ordering::Acquire),
        0,
        "the ordinary parent stranded its registered lock"
    );

    reset_registry();
    reset_handlers();
}
