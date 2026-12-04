// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S796 deterministic quiesce / TLB-shootdown fixture.
//!
//! The main thread publishes `exiting` through `EXIT` while its sibling is inside an unmap
//! syscall. `terminate_once` then waits in `sched::quiesce_process` for the sibling to leave its
//! CPU. The sibling's unmap completes with a remote TLB shootdown while the quiescing CPU is
//! spinning; aarch64 delivers that invalidation as a maskable SGI. With the bounded IRQ window
//! the quiescing CPU acknowledges it; without it the shooter must release the wait after
//! `ACK_HOLD_NS` and prints `aarch64-smp: tlb shootdown ack release`.
//!
//! The unmap path is the deferred one: `UserAddressSpace::unmap` returns before the flush and the
//! call site drops the address-space lock first, so this fixture isolates the quiesce cycle and
//! does not depend on the separate page-fault deferral.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use raven_abi::types::Handle;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const PAGE: usize = 4096;
/// Large enough that the unmap is still running when the main thread enters quiesce.
const PAGES: usize = 4096;
const REGION_LEN: usize = PAGES * PAGE;
const STACK_LEN: usize = 64 * 1024;

static REGION: AtomicUsize = AtomicUsize::new(0);
static SIBLING_READY: AtomicU32 = AtomicU32::new(0);

extern "C" fn sibling(_arg: usize) -> ! {
    let base = REGION.load(Ordering::Acquire);
    SIBLING_READY.store(1, Ordering::Release);
    println!("quiesce-irq: sibling ready");
    if let Err(error) = sys::unmap(Handle::SELF_PROC, base, REGION_LEN) {
        println!("quiesce-irq: unmap failed errno={}", error.0);
    }
    sys::thread_exit(0)
}

fn main(_args: raven_rt::Args) -> i32 {
    println!("quiesce-irq: start pages={PAGES}");
    let base = match sys::map_anonymous(REGION_LEN) {
        Ok(base) => base,
        Err(error) => {
            println!("quiesce-irq: map failed errno={}", error.0);
            return 1;
        }
    };
    REGION.store(base, Ordering::Release);
    let mut offset = 0usize;
    while offset < REGION_LEN {
        // SAFETY: the anonymous mapping is REGION_LEN bytes and `offset` stays inside it; the
        // write faults each page in so the unmap has translations to invalidate.
        unsafe {
            core::ptr::write_volatile(base.saturating_add(offset) as *mut u8, 1);
        }
        offset = offset.saturating_add(PAGE);
    }
    let stack = match sys::map_anonymous(STACK_LEN) {
        Ok(stack) => stack,
        Err(error) => {
            println!("quiesce-irq: stack map failed errno={}", error.0);
            return 1;
        }
    };
    if let Err(error) = sys::thread_create(
        Handle::SELF_PROC,
        sibling as *const () as usize,
        stack.saturating_add(STACK_LEN),
        0,
    ) {
        println!("quiesce-irq: thread create failed errno={}", error.0);
        return 1;
    }
    // The sibling sets READY immediately before its unmap syscall. Exit while that syscall is
    // live so quiesce waits for a sibling that is on-CPU, and the unmap's flush targets this CPU.
    while SIBLING_READY.load(Ordering::Acquire) == 0 {
        sys::yield_now();
    }
    println!("quiesce-irq: main exit");
    sys::exit(0)
}
