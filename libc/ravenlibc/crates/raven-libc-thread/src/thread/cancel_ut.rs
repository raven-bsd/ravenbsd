// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::kernel::{CreateArgs, KernelCaps};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

static CLEANUPS: AtomicUsize = AtomicUsize::new(0);

fn cleanup_fn(_arg: usize) {
    CLEANUPS.fetch_add(1, Ordering::AcqRel);
}

struct Frame {
    pc: usize,
}

impl KickContext for Frame {
    fn pc(&self) -> usize {
        self.pc
    }
    fn set_pc(&mut self, pc: usize) {
        self.pc = pc;
    }
}

fn kernel() -> crate::test_support::MockKernel {
    crate::test_support::MockKernel::new()
}

#[test]
fn setcancelstate_round_trip() {
    let kernel = kernel();
    assert_eq!(
        setcancelstate(&kernel, PTHREAD_CANCEL_DISABLE),
        Ok(PTHREAD_CANCEL_ENABLE)
    );
    assert_eq!(
        setcancelstate(&kernel, PTHREAD_CANCEL_ENABLE),
        Ok(PTHREAD_CANCEL_DISABLE)
    );
    assert_eq!(
        setcancelstate(&kernel, PTHREAD_CANCEL_MASKED),
        Ok(PTHREAD_CANCEL_ENABLE)
    );
    assert_eq!(
        setcancelstate(&kernel, PTHREAD_CANCEL_ENABLE),
        Ok(PTHREAD_CANCEL_MASKED)
    );
}

#[test]
fn setcancelstate_rejects_a_bad_value() {
    let kernel = kernel();
    assert_eq!(setcancelstate(&kernel, 3), Err(EINVAL));
    assert_eq!(setcancelstate(&kernel, -1), Err(EINVAL));
}

#[test]
fn setcanceltype_round_trip() {
    let kernel = kernel();
    assert_eq!(
        setcanceltype(&kernel, PTHREAD_CANCEL_ASYNCHRONOUS),
        Ok(PTHREAD_CANCEL_DEFERRED)
    );
    assert_eq!(
        setcanceltype(&kernel, PTHREAD_CANCEL_DEFERRED),
        Ok(PTHREAD_CANCEL_ASYNCHRONOUS)
    );
    assert_eq!(setcanceltype(&kernel, 1), Err(EINVAL));
}

#[test]
fn no_request_means_no_pending_cancellation() {
    let kernel = kernel();
    let pthread = crate::thread::current_pthread(&kernel);
    pthread
        .cancel
        .store(crate::limits::CANCEL_ENABLE, Ordering::Release);
    assert!(!cancellation_pending(&kernel));
    testcancel(&kernel);
}

#[test]
fn a_disabled_thread_ignores_a_request() {
    let kernel = kernel();
    let pthread = crate::thread::current_pthread(&kernel);
    pthread
        .cancel
        .store(crate::limits::CANCEL_REQUESTED, Ordering::Release);
    testcancel(&kernel);
}

#[test]
fn a_masked_thread_defers() {
    let kernel = kernel();
    let pthread = crate::thread::current_pthread(&kernel);
    pthread.cancel.store(
        crate::limits::CANCEL_ENABLE
            | crate::limits::CANCEL_REQUESTED
            | crate::limits::CANCEL_MASKED,
        Ordering::Release,
    );
    testcancel(&kernel);
}

#[test]
fn an_enabled_request_exits() {
    let _serial = crate::test_support::serial();
    let kernel = kernel();
    let pthread = crate::thread::current_pthread(&kernel);
    pthread.cancel.store(
        crate::limits::CANCEL_ENABLE | crate::limits::CANCEL_REQUESTED,
        Ordering::Release,
    );
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| testcancel(&kernel)));
    assert!(result.is_err());
    pthread
        .cancel
        .store(crate::limits::CANCEL_ENABLE, Ordering::Release);
}

#[test]
fn cancel_records_the_request_without_pg7() {
    let _serial = crate::test_support::serial();
    let kernel = crate::test_support::MockKernel::with_caps(KernelCaps::minimal());
    let pthread = crate::thread::current_pthread_mut(&kernel);
    pthread.tid.store(100, Ordering::Release);
    pthread.handle = 5;
    assert_eq!(cancel(&kernel, kernel.tcb()), Ok(()));
    assert_eq!(
        pthread.cancel.load(Ordering::Acquire) & crate::limits::CANCEL_REQUESTED,
        crate::limits::CANCEL_REQUESTED
    );
}

#[test]
fn cancel_of_a_null_thread_is_esrch() {
    let kernel = kernel();
    assert_eq!(cancel(&kernel, 0), Err(ESRCH));
}

#[test]
fn on_kick_does_nothing_without_a_request() {
    let kernel = kernel();
    let mut frame = Frame { pc: 0 };
    assert_eq!(on_kick(&kernel, &mut frame), KickAction::Nothing);
}

#[test]
fn on_kick_cancels_asynchronously() {
    let kernel = kernel();
    let pthread = crate::thread::current_pthread(&kernel);
    pthread.cancel.store(
        crate::limits::CANCEL_ENABLE
            | crate::limits::CANCEL_REQUESTED
            | crate::limits::CANCEL_ASYNC,
        Ordering::Release,
    );
    let mut frame = Frame { pc: 0 };
    assert_eq!(on_kick(&kernel, &mut frame), KickAction::CancelNow);
    pthread
        .cancel
        .store(crate::limits::CANCEL_ENABLE, Ordering::Release);
}

#[test]
fn on_kick_rewrites_only_inside_the_window() {
    let kernel = kernel();
    let pthread = crate::thread::current_pthread(&kernel);
    pthread.cancel.store(
        crate::limits::CANCEL_ENABLE | crate::limits::CANCEL_REQUESTED,
        Ordering::Release,
    );
    set_cancel_window(0x1000, 0x1100, 0x2000);
    let mut inside = Frame { pc: 0x1040 };
    assert_eq!(on_kick(&kernel, &mut inside), KickAction::RewritePc(0x2000));
    assert_eq!(inside.pc, 0x2000);
    let mut outside = Frame { pc: 0x1200 };
    assert_eq!(on_kick(&kernel, &mut outside), KickAction::Nothing);
    assert_eq!(outside.pc, 0x1200);
    set_cancel_window(0, 0, 0);
    pthread
        .cancel
        .store(crate::limits::CANCEL_ENABLE, Ordering::Release);
}

#[test]
fn cleanup_handlers_run_in_lifo_order() {
    let _serial = crate::test_support::serial();
    CLEANUPS.store(0, Ordering::Release);
    let kernel = kernel();
    let mut first = Cleanup {
        next: 0,
        function: cleanup_fn,
        arg: 1,
    };
    let mut second = Cleanup {
        next: 0,
        function: cleanup_fn,
        arg: 2,
    };
    push_cleanup(&kernel, &mut first);
    push_cleanup(&kernel, &mut second);
    run_cleanup(&kernel);
    assert_eq!(CLEANUPS.load(Ordering::Acquire), 2);
    assert_eq!(crate::thread::current_pthread(&kernel).cancelbuf, 0);
}

#[test]
fn popping_without_running_removes_the_node() {
    let _serial = crate::test_support::serial();
    CLEANUPS.store(0, Ordering::Release);
    let kernel = kernel();
    let mut node = Cleanup {
        next: 0,
        function: cleanup_fn,
        arg: 0,
    };
    push_cleanup(&kernel, &mut node);
    pop_cleanup(&kernel, &mut node, false);
    run_cleanup(&kernel);
    assert_eq!(CLEANUPS.load(Ordering::Acquire), 0);
}

#[test]
fn popping_with_running_calls_the_function() {
    let _serial = crate::test_support::serial();
    CLEANUPS.store(0, Ordering::Release);
    let kernel = kernel();
    let mut node = Cleanup {
        next: 0,
        function: cleanup_fn,
        arg: 0,
    };
    push_cleanup(&kernel, &mut node);
    pop_cleanup(&kernel, &mut node, true);
    assert_eq!(CLEANUPS.load(Ordering::Acquire), 1);
}

#[test]
fn the_cancel_window_is_readable() {
    set_cancel_window(1, 2, 3);
    assert_eq!(cancel_window(), (1, 2, 3));
    set_cancel_window(0, 0, 0);
}

#[test]
fn the_cancel_kick_is_thread_kick_bit_1() {
    assert_eq!(SIGCANCEL_BIT, KICK_CANCEL);
}

#[test]
fn cancellation_runs_cleanup_and_exits_with_pthread_canceled() {
    let _serial = crate::test_support::serial();
    CLEANUPS.store(0, Ordering::Release);
    let kernel = kernel();
    let mut node = Cleanup {
        next: 0,
        function: cleanup_fn,
        arg: 0,
    };
    push_cleanup(&kernel, &mut node);
    let pthread = crate::thread::current_pthread(&kernel);
    pthread.cancel.store(
        crate::limits::CANCEL_ENABLE | crate::limits::CANCEL_REQUESTED,
        Ordering::Release,
    );
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| testcancel(&kernel)));
    assert!(result.is_err());
    assert_eq!(CLEANUPS.load(Ordering::Acquire), 1, "cleanup handler ran");
    assert_eq!(
        pthread.result, PTHREAD_CANCELED,
        "exit result is PTHREAD_CANCELED"
    );
    pthread
        .cancel
        .store(crate::limits::CANCEL_ENABLE, Ordering::Release);
}

#[test]
fn asynchronous_cancellation_acts_at_the_state_change() {
    let _serial = crate::test_support::serial();
    let kernel = kernel();
    let pthread = crate::thread::current_pthread(&kernel);
    pthread.cancel.store(
        crate::limits::CANCEL_ENABLE | crate::limits::CANCEL_REQUESTED,
        Ordering::Release,
    );
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        setcanceltype(&kernel, PTHREAD_CANCEL_ASYNCHRONOUS)
    }));
    assert!(result.is_err());
    assert_eq!(pthread.result, PTHREAD_CANCELED);
    pthread
        .cancel
        .store(crate::limits::CANCEL_ENABLE, Ordering::Release);
}

/// `THREAD_KICK` bit 1: the kernel's cancellation kick (`raven_abi::signal::KICK_CANCEL`).
const KICK_CANCEL: u64 = 1 << 1;

/// A kernel that follows the production `THREAD_KICK` contract: the bits are a 32-bit kick
/// word, an invalid word is `EINVAL`, and a valid kick clears an interruptible block.
struct WakeKernel {
    current: AtomicUsize,
    blocked: AtomicBool,
    kicked: AtomicU64,
}

impl WakeKernel {
    fn new(caller: usize) -> Self {
        Self {
            current: AtomicUsize::new(caller),
            blocked: AtomicBool::new(true),
            kicked: AtomicU64::new(0),
        }
    }

    fn set_current(&self, tcb: usize) {
        self.current.store(tcb, Ordering::Release);
    }

    fn is_blocked(&self) -> bool {
        self.blocked.load(Ordering::Acquire)
    }

    fn kicked(&self) -> u64 {
        self.kicked.load(Ordering::Acquire)
    }
}

impl ThreadKernel for WakeKernel {
    fn caps(&self) -> KernelCaps {
        KernelCaps::full()
    }

    fn thread_pointer(&self) -> usize {
        raven_libc_tls::tcb::pthread_to_tp(self.current.load(Ordering::Acquire))
    }

    fn set_thread_pointer(&self, tp: usize) -> Result<(), Errno> {
        self.current
            .store(raven_libc_tls::tcb::tp_to_pthread(tp), Ordering::Release);
        Ok(())
    }

    fn tid_self(&self) -> Result<i32, Errno> {
        Ok(100)
    }

    fn create(&self, _args: &CreateArgs) -> Result<u32, Errno> {
        Err(ENOSYS)
    }

    fn exit(&self, _code: i32) -> ! {
        panic!("wake test exit")
    }

    fn futex_wait(
        &self,
        _word: &core::sync::atomic::AtomicU32,
        _expected: u32,
        _rel_ns: Option<u64>,
    ) -> Result<(), Errno> {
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
        Err(ENOSYS)
    }

    fn unmap(&self, _addr: usize, _len: usize) -> Result<(), Errno> {
        Ok(())
    }

    fn protect_none(&self, _addr: usize, _len: usize) -> Result<(), Errno> {
        Ok(())
    }

    fn kick(&self, handle: u32, bits: u64) -> Result<(), Errno> {
        if handle != 5 {
            return Err(ESRCH);
        }
        let bits = u32::try_from(bits).map_err(|_| EINVAL)?;
        if bits & KICK_CANCEL as u32 == 0 {
            return Err(EINVAL);
        }
        self.kicked.fetch_or(u64::from(bits), Ordering::AcqRel);
        self.blocked.store(false, Ordering::Release);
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
        |_| panic!("wake test trampoline")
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
fn cancel_wakes_a_blocked_target() {
    let _serial = crate::test_support::serial();
    CLEANUPS.store(0, Ordering::Release);
    crate::raw::install_exit_hook(|code| std::panic::panic_any(code));

    let target = leak_thread(200, 5);
    let target_address = target as *mut raven_libc_tls::Pthread as usize;
    let caller = leak_thread(100, 0);
    let caller_address = caller as *mut raven_libc_tls::Pthread as usize;
    let kernel = WakeKernel::new(caller_address);

    kernel.set_current(target_address);
    let mut node = Cleanup {
        next: 0,
        function: cleanup_fn,
        arg: 0,
    };
    push_cleanup(&kernel, &mut node);
    assert!(kernel.is_blocked());

    kernel.set_current(caller_address);
    assert_eq!(
        cancel(&kernel, target_address),
        Ok(()),
        "pthread_cancel must issue a valid THREAD_KICK"
    );
    assert!(!kernel.is_blocked(), "the blocked target must be woken");
    assert_eq!(
        kernel.kicked() & KICK_CANCEL,
        KICK_CANCEL,
        "the kick carries the cancellation bit"
    );
    assert_eq!(
        target.cancel.load(Ordering::Acquire) & crate::limits::CANCEL_REQUESTED,
        crate::limits::CANCEL_REQUESTED
    );

    kernel.set_current(target_address);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| testcancel(&kernel)));
    assert!(
        outcome.is_err(),
        "the woken target exits at its cancellation point"
    );
    assert_eq!(CLEANUPS.load(Ordering::Acquire), 1, "cleanup handler ran");
    assert_eq!(target.result, PTHREAD_CANCELED);
}
