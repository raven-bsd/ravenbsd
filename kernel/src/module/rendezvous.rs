// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Synchronous module actions on online CPUs. Like FreeBSD's action-only
//! `smp_rendezvous_cpus`, a CPU acknowledges after its last use of the callback
//! and argument, while still running with interrupts masked.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use raven_abi::errno::Errno;
use raven_module::ModuleCpuFn;

use crate::sched::smp::{online_cpus, percpu};
use crate::{sync, time};

const WAIT_NS: u64 = 1_000_000_000;

static ACTIVE: spin::Mutex<()> = spin::Mutex::new(());
static ACTION: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static ARGUMENT: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
/// CPUs that may still claim this action, and CPUs that have yet to finish it.
static QUEUED: AtomicU64 = AtomicU64::new(0);
static PENDING: AtomicU64 = AtomicU64::new(0);

/// Run a module callback on the selected online CPUs. The caller must be in
/// thread context, hold no spinlocks, and keep the action and argument live
/// until return. Callbacks run masked and cannot block or invoke a rendezvous.
pub(super) unsafe extern "C" fn call(
    cpu: c_int,
    action: Option<ModuleCpuFn>,
    argument: *mut c_void,
) -> c_int {
    let Some(action) = action else {
        return c_int::from(Errno::EINVAL.0);
    };
    let online = online_cpus();
    let mask = if cpu == -1 {
        u64::MAX >> 64usize.saturating_sub(online)
    } else {
        let Ok(target) = usize::try_from(cpu) else {
            return c_int::from(Errno::ENXIO.0);
        };
        if target >= online {
            return c_int::from(Errno::ENXIO.0);
        }
        1u64 << target
    };

    // Pin the caller and restore its IRQ state on return. A CPU waiting on
    // another sender must still be able to take that sender's IPI.
    let _pinned = sync::critical();
    // SAFETY: the module runs after the architecture has installed all IRQ gates.
    unsafe { sync::enable_interrupts() };
    let _active = ACTIVE.lock();
    let here = percpu::this_cpu();
    ACTION.store(action as *mut (), Ordering::Relaxed);
    ARGUMENT.store(argument, Ordering::Relaxed);
    PENDING.store(mask, Ordering::Relaxed);
    QUEUED.store(mask, Ordering::Release);

    let mut error = 0;
    for target in 0..online {
        let bit = 1u64 << target;
        if target != here && mask & bit != 0 && !send(target) {
            cancel(bit);
            error = c_int::from(Errno::EIO.0);
        }
    }

    if mask & (1u64 << here) != 0 {
        let _masked = sync::critical();
        handle_ipi();
    }
    if !wait() {
        cancel(u64::MAX);
        // A claimed action may still be dereferencing the argument. Neither
        // it nor the executable mapping can be retired until it acknowledges.
        assert!(wait(), "module cross-CPU action did not return");
        return c_int::from(Errno::ETIMEDOUT.0);
    }
    error
}

fn cancel(mask: u64) {
    let cancelled = QUEUED.fetch_and(!mask, Ordering::AcqRel) & mask;
    PENDING.fetch_and(!cancelled, Ordering::Release);
}

fn wait() -> bool {
    let deadline = time::now_ns().saturating_add(WAIT_NS);
    while PENDING.load(Ordering::Acquire) != 0 {
        if time::now_ns() >= deadline {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

#[cfg(target_arch = "aarch64")]
fn send(target: usize) -> bool {
    crate::arch::aarch64::gic::send_sgi(target, 2).is_ok()
}

#[cfg(target_arch = "x86_64")]
fn send(target: usize) -> bool {
    crate::arch::x86_64::ipi::send_call(target);
    true
}

/// Called by the call-IPI vector, and by the sender with local IRQs masked.
pub(crate) fn handle_ipi() {
    let bit = 1u64 << percpu::this_cpu();
    if QUEUED.fetch_and(!bit, Ordering::AcqRel) & bit == 0 {
        return;
    }
    // SAFETY: claiming the bit acquires the release publication of both
    // pointers. The sender cannot remove or replace them before our ack.
    unsafe {
        let action: ModuleCpuFn = core::mem::transmute(ACTION.load(Ordering::Relaxed));
        action(ARGUMENT.load(Ordering::Relaxed));
    }
    PENDING.fetch_and(!bit, Ordering::Release);
}
