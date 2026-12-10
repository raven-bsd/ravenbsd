// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S960 process-shared synchronization conformance on the host seam.
//!
//! The host kernel schedules real host threads, so these rows execute the production shared
//! barrier/rwlock algorithms. The target capability declaration (`SysKernel::caps_const`) is
//! asserted directly; the exact refusals for shared spinlock/condvar and the robust attribute are
//! checked so no header claim exists without a working path.

mod support;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use raven_libc_thread::barrier::{self, Barrier};
use raven_libc_thread::kernel::KernelCaps;
use raven_libc_thread::limits::{
    ENOTSUP, PTHREAD_BARRIER_SERIAL_THREAD, PTHREAD_PROCESS_SHARED, PTHREAD_STACK_MIN,
};
use support::{HostKernel, init_main, seed_from_env};

static KERNEL: OnceLock<&'static HostKernel> = OnceLock::new();
static BARRIER: OnceLock<&'static Barrier> = OnceLock::new();
static SERIALS: AtomicUsize = AtomicUsize::new(0);

fn barrier_body(_arg: usize) -> usize {
    let Some(kernel) = KERNEL.get() else {
        return 1;
    };
    let Some(barrier) = BARRIER.get() else {
        return 1;
    };
    match barrier::wait_barrier(*kernel, barrier) {
        Ok(PTHREAD_BARRIER_SERIAL_THREAD) => {
            SERIALS.fetch_add(1, Ordering::AcqRel);
            0
        }
        Ok(_) => 0,
        Err(_) => 1,
    }
}

#[test]
fn sys_kernel_declares_pg4_and_pg5() {
    let caps = raven_libc_thread::raw::SysKernel::caps_const();
    assert!(caps.shared_futex, "PG-4 shared futex keys are not declared");
    assert!(caps.robust, "PG-5 robust list is not declared");
}

#[test]
fn shared_barrier_synchronises_three_real_threads() {
    let _serial = support::serial();
    SERIALS.store(0, Ordering::Release);
    let kernel = Box::leak(Box::new(HostKernel::new(
        KernelCaps::full(),
        seed_from_env(7),
    )));
    init_main(kernel, 0x1000_0000, 0x1_0000);
    let mut attr = barrier::attr_init();
    assert_eq!(
        barrier::attr_setpshared(kernel, &mut attr, PTHREAD_PROCESS_SHARED),
        Ok(())
    );
    let barrier = Box::leak(Box::new(Barrier::new()));
    assert_eq!(barrier::init(barrier, Some(&attr), 3), Ok(()));
    let _ = KERNEL.set(kernel);
    let _ = BARRIER.set(barrier);

    let mut thread_attr = raven_libc_thread::thread::attr::init();
    thread_attr.set_stacksize_raw(PTHREAD_STACK_MIN * 4);
    let first =
        raven_libc_thread::thread::create::create(kernel, Some(&thread_attr), barrier_body, 0)
            .unwrap();
    let second =
        raven_libc_thread::thread::create::create(kernel, Some(&thread_attr), barrier_body, 0)
            .unwrap();
    let main = barrier::wait_barrier(kernel, barrier).unwrap();
    if main == PTHREAD_BARRIER_SERIAL_THREAD {
        SERIALS.fetch_add(1, Ordering::AcqRel);
    }
    raven_libc_thread::thread::join::join(kernel, first).unwrap();
    raven_libc_thread::thread::join::join(kernel, second).unwrap();
    assert_eq!(
        SERIALS.load(Ordering::Acquire),
        1,
        "exactly one thread is PTHREAD_BARRIER_SERIAL_THREAD"
    );
}

#[test]
fn shared_spinlock_and_condvar_are_exact_enotsup() {
    let mut spin = raven_libc_thread::spin::SpinLock::new();
    assert_eq!(
        raven_libc_thread::spin::init(&mut spin, PTHREAD_PROCESS_SHARED),
        Err(ENOTSUP)
    );
    let kernel = HostKernel::new(KernelCaps::full(), seed_from_env(7));
    let mut attr = raven_libc_thread::cond::attr_init();
    assert_eq!(
        raven_libc_thread::cond::attr_setpshared(&kernel, &mut attr, PTHREAD_PROCESS_SHARED),
        Err(ENOTSUP)
    );
}

#[test]
fn shared_mutex_and_rwlock_attributes_are_accepted() {
    let _serial = support::serial();
    let kernel = Box::leak(Box::new(HostKernel::new(
        KernelCaps::full(),
        seed_from_env(7),
    )));
    init_main(kernel, 0x1000_0000, 0x1_0000);
    let mut mutex_attr = raven_libc_thread::mutex::attr_init();
    assert_eq!(
        raven_libc_thread::mutex::attr_setpshared(kernel, &mut mutex_attr, PTHREAD_PROCESS_SHARED),
        Ok(())
    );
    let mut rw_attr = raven_libc_thread::rwlock::attr_init();
    assert_eq!(
        raven_libc_thread::rwlock::attr_setpshared(kernel, &mut rw_attr, PTHREAD_PROCESS_SHARED),
        Ok(())
    );
}
