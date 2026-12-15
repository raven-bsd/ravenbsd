// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Exercise the real AArch64 user-return hook without an EL0 workload or a timing race.
//! The workers start on fresh kernel stacks with the user-thread flag set before publication.
//! This isolates return-boundary ownership from exception entry and scheduler retirement filters.

use alloc::sync::{Arc, Weak};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::aarch64::vectors::aarch64_restore_user_tls;
use crate::sched::{self, Thread};
use crate::{boot, kprintln};

static VICTIM: spin::Mutex<Option<Weak<Thread>>> = spin::Mutex::new(None);
static NORMAL_RETURNED: AtomicBool = AtomicBool::new(false);

pub fn run() -> ! {
    if let Err(error) = crate::sched::init() {
        kprintln!("user-return-retirement: init failed: {error:?}");
        fail("scheduler init");
    }
    let normal = worker("return-normal", normal_return);
    let victim = worker("return-retiring", retiring_return);
    *VICTIM.lock() = Some(Arc::downgrade(&victim));
    if !sched::enqueue(normal) || !sched::enqueue(victim) {
        fail("enqueue");
    }
    if sched::spawn_kernel("return-monitor", monitor).is_err() {
        fail("monitor");
    }
    sched::start()
}

fn worker(name: &str, entry: extern "C" fn() -> !) -> Arc<Thread> {
    let thread = super::super::new_kernel_thread(name, || fail("wrong trampoline"))
        .unwrap_or_else(|_| fail("worker"));
    // SAFETY: the scheduler has not started and this thread is not published to a run queue.
    // The weak registry cannot observe the value; the allocation has one owning reference.
    // `prepare_stack`'s AArch64 switch frame is x19..x30 (96 bytes); replace only its x30
    // trampoline. The worker starts at EL1 with the normal 16-byte-aligned stack top, so it
    // can test the return hook without entering EL0.
    unsafe {
        let pointer = Arc::as_ptr(&thread).cast_mut();
        (*pointer).user = true;
        (thread.saved_rsp() as *mut u64)
            .add(11)
            .write(entry as *const () as u64);
    }
    thread
}

extern "C" fn normal_return() -> ! {
    let _ = sched::with_current_thread(|thread| thread.set_tls_base(0x1234));
    aarch64_restore_user_tls();
    let tls: u64;
    // SAFETY: reading the current thread's TLS register at EL1 has no side effects.
    unsafe {
        core::arch::asm!("mrs {}, tpidr_el0", out(reg) tls, options(nomem, nostack));
    }
    if tls != 0x1234 {
        fail("normal TLS");
    }
    NORMAL_RETURNED.store(true, Ordering::Release);
    kprintln!("user-return-retirement: normal TLS ok");
    sched::exit_thread(0)
}

extern "C" fn retiring_return() -> ! {
    kprintln!("user-return-retirement: retiring hook");
    // Publish retirement while already executing in the kernel: a current-EL IRQ cannot
    // preempt this worker, so it reaches the specific return-boundary branch under test.
    let _ = sched::with_current_thread(|thread| thread.exec_retire.store(true, Ordering::Release));
    aarch64_restore_user_tls();
    fail("retired thread returned")
}

fn monitor() {
    // Both workers precede this monitor on the single-CPU FIFO run queue and never yield.
    // `exit_thread` switched onto our stack, so its handoff is now safe to reap.
    super::super::publish_reap_handoff();
    super::super::reap_dead();
    aarch64_restore_user_tls(); // A kernel-thread return must remain a no-op.
    if !NORMAL_RETURNED.load(Ordering::Acquire) {
        fail("normal return missing");
    }
    let victim = VICTIM
        .lock()
        .take()
        .unwrap_or_else(|| fail("missing victim"));
    let references = victim.strong_count();
    if references != 0 {
        kprintln!("user-return-retirement: leaked refs={references}");
        fail("thread reference retained");
    }
    kprintln!("user-return-retirement: retired refs=0 ok");
    boot::exit_qemu(0x10)
}

fn fail(reason: &str) -> ! {
    kprintln!("user-return-retirement: failed {reason}");
    boot::exit_qemu(0x11)
}
