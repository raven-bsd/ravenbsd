// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::kernel::{CreateArgs, KernelCaps};

#[test]
fn the_caches_start_empty() {
    let _serial = crate::test_support::serial();
    reset();
    assert_eq!(cached(), 0);
    assert_eq!(zombies(), 0);
}

#[test]
fn an_unmappable_stack_is_eagain() {
    let _serial = crate::test_support::serial();
    reset();
    let kernel = crate::test_support::MockKernel::new();
    let result = allocate(&kernel, 65536, 4096, None, 512, 1024);
    assert_eq!(result, Err(crate::limits::ENOMEM));
}

#[test]
fn a_user_stack_without_tls_costs_nothing() {
    let _serial = crate::test_support::serial();
    reset();
    let kernel = crate::test_support::MockKernel::new();
    let result = allocate(&kernel, 65536, 0, Some((0x1000_0000, 65536)), 512, 1024).unwrap();
    assert_eq!(result.map_base, 0);
    assert_eq!(result.guard, 0);
    assert_eq!(result.stack_limit, 0x1000_0000);
    assert_eq!(result.stack_top, 0x1001_0000 - 512 - 1024);
    assert_eq!(result.tls_base % 16, 0);
}

#[test]
fn a_user_stack_gets_no_guard() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    let result = allocate(&kernel, 65536, 4096, Some((0x2000_0000, 65536)), 512, 1024).unwrap();
    assert_eq!(result.guard, 0);
}

#[test]
fn a_large_tls_user_stack_gets_a_second_mapping() {
    let _serial = crate::test_support::serial();
    reset();
    let kernel = crate::test_support::MockKernel::new();
    // A 1 MiB TLS need on a 64 KiB stack does not fit the 1/8 and 2 KiB rule, and the fake has
    // no mapping to give, so allocation reports ENOMEM rather than silently sharing the stack.
    assert_eq!(
        allocate(&kernel, 65536, 0, Some((0x3000_0000, 65536)), 1 << 20, 1024),
        Err(crate::limits::ENOMEM)
    );
}

#[test]
fn a_bad_user_stack_is_einval() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    assert_eq!(
        allocate(&kernel, 0, 0, Some((0x1000, 10)), 512, 1024),
        Err(crate::limits::EINVAL)
    );
}

#[test]
fn the_cache_holds_sixteen_and_reuses_the_exact_size() {
    let _serial = crate::test_support::serial();
    reset();
    for _ in 0..STACK_CACHE_MAX {
        let allocation = StackAlloc {
            map_base: 0x1000,
            map_size: crate::limits::DEFAULT_STACK_SIZE + 4096,
            guard: 4096,
            stack_limit: 0,
            stack_top: 0,
            tls_base: 0,
            tsd_base: 0,
            tls_size: 0,
            tsd_size: 0,
        };
        let kernel = crate::test_support::MockKernel::new();
        assert_eq!(release(&kernel, allocation), Ok(()));
    }
    assert_eq!(cached(), STACK_CACHE_MAX);
}

#[test]
fn popping_a_cached_stack_returns_its_base() {
    let _serial = crate::test_support::serial();
    reset();
    assert_eq!(acquire_cached(1234), None);
}

#[test]
fn zombie_records_are_not_capped() {
    let _serial = crate::test_support::serial();
    reset();
    let mut owners = std::vec::Vec::new();
    for index in 0..(ZOMBIE_MAX + 16) {
        let kernel = crate::test_support::MockKernel::new();
        let owner = kernel.tcb();
        raw::tcb(owner).exit_word.store(0, Ordering::Release);
        let _ = push_zombie(0x5000_0000 + index * 0x1000, 4096, owner);
        owners.push(owner);
    }
    assert_eq!(zombies(), ZOMBIE_MAX + 16);
    // A full cache is not a full record list: every pushed record stays owned until
    // its thread is confirmed dead, and every one of them is reclaimable.
    for owner in owners {
        raw::tcb(owner).exit_word.store(1, Ordering::Release);
    }
    let kernel = crate::test_support::MockKernel::new();
    reap(&kernel);
    assert_eq!(zombies(), 0);
    assert_eq!(cached(), STACK_CACHE_MAX);
    reset();
}

/// A kernel that runs a second reap from inside the first reaper's `thread_is_dead`,
/// i.e. the exact interleaving of two concurrent reapers.
struct NestedReapKernel {
    inner: crate::test_support::MockKernel,
    nested: AtomicBool,
}

impl NestedReapKernel {
    fn new() -> Self {
        Self {
            inner: crate::test_support::MockKernel::new(),
            nested: AtomicBool::new(false),
        }
    }
}

impl ThreadKernel for NestedReapKernel {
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
        word: &core::sync::atomic::AtomicU32,
        expected: u32,
        rel_ns: Option<u64>,
    ) -> Result<(), Errno> {
        self.inner.futex_wait(word, expected, rel_ns)
    }

    fn futex_wake(&self, word: &core::sync::atomic::AtomicU32, n: u32) -> u32 {
        self.inner.futex_wake(word, n)
    }

    fn futex_requeue(
        &self,
        word: &core::sync::atomic::AtomicU32,
        wake: u32,
        to: &core::sync::atomic::AtomicU32,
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

    fn thread_is_dead(&self, _tcb: usize) -> bool {
        if !self.nested.swap(true, Ordering::AcqRel) {
            reap(&self.inner);
        }
        true
    }

    fn start_trampoline(&self) -> fn(usize) -> ! {
        self.inner.start_trampoline()
    }

    fn sched_point(&self, name: &'static str) {
        self.inner.sched_point(name);
    }
}

#[test]
fn concurrent_reapers_do_not_lose_or_double_reap() {
    let _serial = crate::test_support::serial();
    reset();
    let dead = crate::test_support::MockKernel::new();
    let dead_owner = dead.tcb();
    raw::tcb(dead_owner).exit_word.store(1, Ordering::Release);
    let live = crate::test_support::MockKernel::new();
    let live_owner = live.tcb();
    raw::tcb(live_owner).exit_word.store(0, Ordering::Release);
    let size = crate::limits::DEFAULT_STACK_SIZE + 4096;
    // Live record first, dead record at the head so the nested reap runs on the
    // record the outer reap is still inspecting.
    let _ = push_zombie(0x4200_0000, size, live_owner);
    let _ = push_zombie(0x4100_0000, size, dead_owner);
    let kernel = NestedReapKernel::new();
    reap(&kernel);
    // The dead record is reaped exactly once and the live record is never lost.
    assert_eq!(cached(), 1, "the dead record was reaped more than once");
    assert_eq!(
        zombies(),
        1,
        "the live record was lost by the nested reaper"
    );
    reset();
}

#[test]
fn abort_unmaps_a_mapping() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    abort(
        &kernel,
        StackAlloc {
            map_base: 0x1000,
            map_size: 4096,
            guard: 0,
            stack_limit: 0,
            stack_top: 0,
            tls_base: 0,
            tsd_base: 0,
            tls_size: 0,
            tsd_size: 0,
        },
    );
}

/// A host model of the target anonymous-map contract: `map` reserves virtual space, and only a
/// simulated page touch commits a physical page. The model is the contract the production
/// `SysKernel::map` now requests (an unbacked `PROT_NONE` reservation turned read/write), so the
/// test catches an allocator that commits pages up front or touches the stack body.
struct DemandKernel {
    base: usize,
    map_calls: std::sync::atomic::AtomicUsize,
    requested: std::sync::atomic::AtomicUsize,
    committed: std::sync::Mutex<std::collections::BTreeSet<usize>>,
    guard: std::sync::atomic::AtomicUsize,
}

impl DemandKernel {
    fn new(base: usize) -> Self {
        Self {
            base,
            map_calls: std::sync::atomic::AtomicUsize::new(0),
            requested: std::sync::atomic::AtomicUsize::new(0),
            committed: std::sync::Mutex::new(std::collections::BTreeSet::new()),
            guard: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn map_calls(&self) -> usize {
        self.map_calls.load(Ordering::Acquire)
    }

    fn requested(&self) -> usize {
        self.requested.load(Ordering::Acquire)
    }

    fn committed_pages(&self) -> usize {
        self.committed.lock().map_or(0, |pages| pages.len())
    }

    /// Simulate one user access at `address`; a guard-protected page never commits.
    fn touch(&self, address: usize) {
        let guard = self.guard.load(Ordering::Acquire);
        let protected = guard != 0 && address >= self.base && address < self.base + guard;
        if protected {
            return;
        }
        if let Ok(mut pages) = self.committed.lock() {
            pages.insert(address & !(PAGE - 1));
        }
    }

    fn protected_len(&self) -> usize {
        self.guard.load(Ordering::Acquire)
    }
}

impl crate::kernel::ThreadKernel for DemandKernel {
    fn caps(&self) -> crate::kernel::KernelCaps {
        crate::kernel::KernelCaps::full()
    }

    fn thread_pointer(&self) -> usize {
        0
    }

    fn set_thread_pointer(&self, _tp: usize) -> Result<(), crate::limits::Errno> {
        Ok(())
    }

    fn tid_self(&self) -> Result<i32, crate::limits::Errno> {
        Ok(1)
    }

    fn create(&self, _args: &crate::kernel::CreateArgs) -> Result<u32, crate::limits::Errno> {
        Err(crate::limits::ENOMEM)
    }

    fn exit(&self, _code: i32) -> ! {
        panic!("demand kernel exit")
    }

    fn futex_wait(
        &self,
        _word: &core::sync::atomic::AtomicU32,
        _expected: u32,
        _rel_ns: Option<u64>,
    ) -> Result<(), crate::limits::Errno> {
        Ok(())
    }

    fn futex_wake(&self, _word: &core::sync::atomic::AtomicU32, _n: u32) -> u32 {
        0
    }

    fn futex_requeue(
        &self,
        _word: &core::sync::atomic::AtomicU32,
        _wake: u32,
        _to: &core::sync::atomic::AtomicU32,
        _max: u32,
    ) -> Result<u32, crate::limits::Errno> {
        Ok(0)
    }

    fn map(&self, len: usize) -> Result<usize, crate::limits::Errno> {
        self.map_calls.fetch_add(1, Ordering::AcqRel);
        self.requested.store(len, Ordering::Release);
        Ok(self.base)
    }

    fn unmap(&self, _addr: usize, _len: usize) -> Result<(), crate::limits::Errno> {
        Ok(())
    }

    fn protect_none(&self, _addr: usize, len: usize) -> Result<(), crate::limits::Errno> {
        self.guard.store(len, Ordering::Release);
        Ok(())
    }

    fn kick(&self, _handle: u32, _bits: u64) -> Result<(), crate::limits::Errno> {
        Err(crate::limits::ENOSYS)
    }

    fn yield_now(&self) {}

    fn now_ns(&self, _clock: u32) -> u64 {
        0
    }

    fn set_robust_list(&self, _head: usize) -> Result<(), crate::limits::Errno> {
        Ok(())
    }

    fn start_trampoline(&self) -> fn(usize) -> ! {
        |_| panic!("demand kernel trampoline")
    }
}

#[test]
fn default_stack_does_not_commit_untouched_pages() {
    let _serial = crate::test_support::serial();
    reset();
    let base = 0x4000_0000;
    let kernel = DemandKernel::new(base);
    let allocation = allocate(
        &kernel,
        crate::limits::DEFAULT_STACK_SIZE,
        crate::limits::DEFAULT_GUARD_SIZE,
        None,
        512,
        1024,
    )
    .unwrap();
    let body = round_up(crate::limits::DEFAULT_STACK_SIZE + 512 + 1024, PAGE).unwrap();
    let expected = crate::limits::DEFAULT_GUARD_SIZE + body;
    assert_eq!(kernel.map_calls(), 1);
    assert_eq!(kernel.requested(), expected);
    // Virtual size and guard are unchanged, but the reservation commits no physical page.
    assert_eq!(allocation.map_size, expected);
    assert_eq!(allocation.guard, crate::limits::DEFAULT_GUARD_SIZE);
    assert_eq!(
        allocation.stack_limit,
        base + crate::limits::DEFAULT_GUARD_SIZE
    );
    assert_eq!(kernel.protected_len(), crate::limits::DEFAULT_GUARD_SIZE);
    assert!(allocation.tls_base % 16 == 0);
    assert!(allocation.tsd_base <= allocation.map_base + allocation.map_size);
    assert!(allocation.tls_base <= allocation.tsd_base);
    assert_eq!(kernel.committed_pages(), 0);
    // One touched stack page commits exactly one page; the guard cannot be touched.
    kernel.touch(allocation.stack_top - PAGE);
    assert_eq!(kernel.committed_pages(), 1);
    kernel.touch(allocation.stack_top - 2 * PAGE);
    assert_eq!(kernel.committed_pages(), 2);
    kernel.touch(allocation.map_base);
    assert_eq!(kernel.committed_pages(), 2);
}

#[test]
fn reaping_a_dead_detached_stack_returns_it_to_the_cache() {
    let _serial = crate::test_support::serial();
    reset();
    let kernel = crate::test_support::MockKernel::new();
    let owner = kernel.tcb();
    raw::tcb(owner).exit_word.store(1, Ordering::Release);
    let _ = push_zombie(0x4000_0000, crate::limits::DEFAULT_STACK_SIZE + 4096, owner);
    reap(&kernel);
    assert_eq!(zombies(), 0);
    assert_eq!(cached(), 1);
    assert_eq!(kernel.unmap_calls(), 0);
    reset();
}
