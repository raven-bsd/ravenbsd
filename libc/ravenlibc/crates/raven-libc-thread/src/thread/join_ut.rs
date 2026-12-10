// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::kernel::{CreateArgs, KernelCaps};
use crate::limits::PTHREAD_CANCELED;
use core::sync::atomic::{AtomicUsize, Ordering};

/// A kernel whose futex wait injects a cancellation request on the first block, then lets the
/// target finish on the next one. That models another thread cancelling a joiner while it waits.
struct JoinKernel {
    joiner: usize,
    target: usize,
    waits: AtomicUsize,
}

impl JoinKernel {
    fn new(joiner: usize, target: usize) -> Self {
        Self {
            joiner,
            target,
            waits: AtomicUsize::new(0),
        }
    }
}

impl ThreadKernel for JoinKernel {
    fn caps(&self) -> KernelCaps {
        KernelCaps::full()
    }

    fn thread_pointer(&self) -> usize {
        raven_libc_tls::tcb::pthread_to_tp(self.joiner)
    }

    fn set_thread_pointer(&self, _tp: usize) -> Result<(), Errno> {
        Ok(())
    }

    fn tid_self(&self) -> Result<i32, Errno> {
        Ok(100)
    }

    fn create(&self, _args: &CreateArgs) -> Result<u32, Errno> {
        Err(ENOTSUP)
    }

    fn exit(&self, _code: i32) -> ! {
        panic!("join test exit")
    }

    fn futex_wait(
        &self,
        _word: &core::sync::atomic::AtomicU32,
        _expected: u32,
        _rel_ns: Option<u64>,
    ) -> Result<(), Errno> {
        if self.waits.fetch_add(1, Ordering::AcqRel) == 0 {
            raw::tcb(self.joiner)
                .cancel
                .fetch_or(crate::limits::CANCEL_REQUESTED, Ordering::AcqRel);
        } else {
            raw::tcb(self.target).exit_word.store(1, Ordering::Release);
        }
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
    ) -> Result<u32, Errno> {
        Ok(0)
    }

    fn map(&self, _len: usize) -> Result<usize, Errno> {
        Err(ENOTSUP)
    }

    fn unmap(&self, _addr: usize, _len: usize) -> Result<(), Errno> {
        Ok(())
    }

    fn protect_none(&self, _addr: usize, _len: usize) -> Result<(), Errno> {
        Ok(())
    }

    fn kick(&self, _handle: u32, _bits: u64) -> Result<(), Errno> {
        Ok(())
    }

    fn yield_now(&self) {}

    fn now_ns(&self, _clock: u32) -> u64 {
        0
    }

    fn set_robust_list(&self, _head: usize) -> Result<(), Errno> {
        Ok(())
    }

    fn start_trampoline(&self) -> fn(usize) -> ! {
        |_| panic!("join test trampoline")
    }
}

fn leak_thread(tid: i32, handle: u32) -> &'static mut raven_libc_tls::Pthread {
    let mut boxed = alloc::boxed::Box::new(raven_libc_tls::Pthread::new(0));
    let address = &mut *boxed as *mut raven_libc_tls::Pthread as usize;
    boxed.self_ptr = address;
    boxed.tid.store(tid, Ordering::Release);
    boxed.handle = handle;
    boxed
        .detach_state
        .store(raven_libc_tls::tcb::DT_JOINABLE, Ordering::Release);
    boxed
        .cancel
        .store(crate::limits::CANCEL_ENABLE, Ordering::Release);
    boxed.prev = &mut *boxed as *mut raven_libc_tls::Pthread;
    boxed.next = &mut *boxed as *mut raven_libc_tls::Pthread;
    alloc::boxed::Box::leak(boxed)
}

#[test]
fn join_cancellation_leaves_the_target_joinable() {
    let _serial = crate::test_support::serial();
    crate::raw::install_exit_hook(|code| std::panic::panic_any(code));

    let joiner = leak_thread(100, 0);
    let joiner_address = joiner as *mut raven_libc_tls::Pthread as usize;
    let target = leak_thread(200, 5);
    let target_address = target as *mut raven_libc_tls::Pthread as usize;
    let kernel = JoinKernel::new(joiner_address, target_address);

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        join(&kernel, target_address)
    }));
    assert!(
        outcome.is_err(),
        "a cancellation while blocked in pthread_join must exit the joiner"
    );
    assert_eq!(joiner.result, PTHREAD_CANCELED);
    assert_eq!(
        target.detach_state.load(Ordering::Acquire),
        raven_libc_tls::tcb::DT_JOINABLE,
        "a cancelled join must leave the target joinable"
    );
}

#[test]
fn a_null_thread_is_esrch() {
    let kernel = crate::test_support::MockKernel::new();
    assert_eq!(join(&kernel, 0), Err(ESRCH));
    assert_eq!(detach(&kernel, 0), Err(ESRCH));
    assert_eq!(tryjoin(&kernel, 0), Err(ESRCH));
}

#[test]
fn joining_self_is_edeadlk() {
    let kernel = crate::test_support::MockKernel::new();
    assert_eq!(join(&kernel, kernel.tcb()), Err(crate::limits::EDEADLK));
}

#[test]
fn detaching_twice_is_einval() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    let peer = crate::test_support::MockKernel::new();
    let pthread = crate::thread::current_pthread(&peer);
    pthread
        .detach_state
        .store(raven_libc_tls::tcb::DT_JOINABLE, Ordering::Release);
    pthread.tid.store(200, Ordering::Release);
    assert_eq!(detach(&kernel, peer.tcb()), Ok(()));
    assert_eq!(detach(&kernel, peer.tcb()), Err(EINVAL));
}

#[test]
fn joining_a_detached_thread_is_einval() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::new();
    let peer = crate::test_support::MockKernel::new();
    let pthread = crate::thread::current_pthread(&peer);
    pthread.tid.store(200, Ordering::Release);
    pthread
        .detach_state
        .store(raven_libc_tls::tcb::DT_DETACHED, Ordering::Release);
    assert_eq!(join(&kernel, peer.tcb()), Err(EINVAL));
}

#[test]
fn a_stale_thread_is_esrch() {
    let kernel = crate::test_support::MockKernel::new();
    let peer = crate::test_support::MockKernel::new();
    let pthread = crate::thread::current_pthread(&peer);
    pthread.tid.store(-1, Ordering::Release);
    assert_eq!(join(&kernel, peer.tcb()), Err(ESRCH));
    assert_eq!(detach(&kernel, peer.tcb()), Err(ESRCH));
}

#[test]
fn self_and_equal() {
    let kernel = crate::test_support::MockKernel::new();
    let current = self_thread(&kernel);
    assert!(equal(current, current));
    assert!(!equal(current, current.wrapping_add(1)));
}

#[test]
fn tryjoin_reports_busy_for_a_live_joinable_thread() {
    let kernel = crate::test_support::MockKernel::new();
    let peer = crate::test_support::MockKernel::new();
    let pthread = crate::thread::current_pthread(&peer);
    pthread.tid.store(200, Ordering::Release);
    pthread
        .detach_state
        .store(raven_libc_tls::tcb::DT_JOINABLE, Ordering::Release);
    assert_eq!(tryjoin(&kernel, peer.tcb()), Err(EBUSY));
}

#[test]
fn getcpuclockid_is_enotsup() {
    assert_eq!(getcpuclockid(1), Err(ENOTSUP));
}
