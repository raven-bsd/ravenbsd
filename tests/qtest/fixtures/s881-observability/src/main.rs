// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S881 observability fixture. It calls the public C entry points so a libc constant cannot
//! satisfy the test: `sched_getcpu` must name the CPU executing the call, and
//! `getrusage(RUSAGE_THREAD)` must either report real counters or the documented `EINVAL`.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use raven_abi::types::Handle;
use raven_libc as _;
use raven_libc_abi::structs::Rusage;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const RUSAGE_SELF: i32 = 0;
const RUSAGE_CHILDREN: i32 = -1;
const RUSAGE_THREAD: i32 = 1;
const EINVAL: i32 = 22;
const WORKER_STACK_SIZE: usize = 64 * 1024;
const SPIN_ITERS: u64 = 20_000_000;

/// A 16-byte-aligned worker stack; `THREAD_CREATE` receives its top.
#[repr(align(16))]
struct WorkerStack([u8; WORKER_STACK_SIZE]);

static mut WORKER_STACK: WorkerStack = WorkerStack([0; WORKER_STACK_SIZE]);
static WORKER_CPU: AtomicI32 = AtomicI32::new(-1);
static WORKER_DONE: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn sched_getcpu() -> i32;
    fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    fn __errno_location() -> *mut i32;
}

fn errno() -> i32 {
    // SAFETY: ravenlibc returns the calling thread's live errno cell.
    unsafe { *__errno_location() }
}

fn spin(iterations: u64) -> u64 {
    let mut value = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..iterations {
        value = value.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    }
    core::hint::black_box(value)
}

fn usage_ns(usage: &Rusage) -> u64 {
    let user = u64::try_from(usage.ru_utime.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .saturating_add(
            u64::try_from(usage.ru_utime.tv_usec)
                .unwrap_or(0)
                .saturating_mul(1_000),
        );
    let system = u64::try_from(usage.ru_stime.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .saturating_add(
            u64::try_from(usage.ru_stime.tv_usec)
                .unwrap_or(0)
                .saturating_mul(1_000),
        );
    user.saturating_add(system)
}

extern "C" fn worker(_arg: usize) -> ! {
    // SAFETY: `sched_getcpu` takes no arguments.
    let cpu = unsafe { sched_getcpu() };
    WORKER_CPU.store(cpu, Ordering::Release);
    WORKER_DONE.store(true, Ordering::Release);
    sys::thread_exit(0)
}

fn main(_args: raven_rt::Args) -> i32 {
    // R02: RUSAGE_THREAD must not answer success with fabricated zero counters. This runs before
    // the worker exists, so a supported single-threaded answer can still be real process usage.
    let mut before = Rusage::ZERO;
    // SAFETY: `before` is a live writable record.
    let first = unsafe { getrusage(RUSAGE_THREAD, &mut before) };
    let first_errno = errno();
    let _ = spin(SPIN_ITERS);
    let mut after = Rusage::ZERO;
    // SAFETY: `after` is a live writable record.
    let second = unsafe { getrusage(RUSAGE_THREAD, &mut after) };
    let second_errno = errno();
    if first == 0 && second == 0 {
        let advanced = usage_ns(&after) > usage_ns(&before);
        let counters = after.ru_minflt != 0
            || after.ru_majflt != 0
            || after.ru_nvcsw != 0
            || after.ru_nivcsw != 0;
        if !advanced || !counters {
            println!(
                "s881: rusage-thread=zero before={} after={} counters={}",
                usage_ns(&before),
                usage_ns(&after),
                u8::from(counters)
            );
            return 1;
        }
        println!(
            "s881: rusage-thread=supported before={} after={}",
            usage_ns(&before),
            usage_ns(&after)
        );
    } else if first == -1 && second == -1 && first_errno == EINVAL && second_errno == EINVAL {
        println!("s881: rusage-thread=unsupported errno={EINVAL}");
    } else {
        println!(
            "s881: rusage-thread=bad first={first} first-errno={first_errno} second={second} second-errno={second_errno}"
        );
        return 1;
    }

    // R03: the self and children rows keep their real time/maxrss fields and their exact
    // success semantics; an unknown selector is still EINVAL.
    let mut self_before = Rusage::ZERO;
    // SAFETY: `self_before` is a live writable record.
    if unsafe { getrusage(RUSAGE_SELF, &mut self_before) } != 0 {
        println!("s881: rusage-self=fail first");
        return 1;
    }
    let _ = spin(SPIN_ITERS);
    let mut self_after = Rusage::ZERO;
    // SAFETY: `self_after` is a live writable record.
    if unsafe { getrusage(RUSAGE_SELF, &mut self_after) } != 0
        || self_after.ru_maxrss <= 0
        || usage_ns(&self_after) < usage_ns(&self_before)
    {
        println!(
            "s881: rusage-self=fail maxrss={} time={}->{}",
            self_after.ru_maxrss,
            usage_ns(&self_before),
            usage_ns(&self_after)
        );
        return 1;
    }
    let mut children = Rusage::ZERO;
    // SAFETY: `children` is a live writable record.
    if unsafe { getrusage(RUSAGE_CHILDREN, &mut children) } != 0 {
        println!("s881: rusage-children=fail");
        return 1;
    }
    let mut unknown = Rusage::ZERO;
    // SAFETY: `unknown` is a live writable record.
    let unknown_rc = unsafe { getrusage(2, &mut unknown) };
    let unknown_errno = errno();
    if unknown_rc != -1 || unknown_errno != EINVAL {
        println!("s881: rusage-selector=fail rc={unknown_rc} errno={unknown_errno}");
        return 1;
    }
    println!(
        "s881: rusage-self=ok children=ok maxrss={} selector=einval",
        self_after.ru_maxrss
    );

    // R01: the second user thread is placed on CPU 1 by the scheduler's round-robin policy; the
    // CPU it reports must be the CPU executing the call, not the old constant zero.
    // SAFETY: `sched_getcpu` takes no arguments.
    let main_cpu = unsafe { sched_getcpu() };
    // SAFETY: the fixture owns WORKER_STACK and only passes its address to THREAD_CREATE; no
    // reference to the mutable static is formed.
    let base = unsafe { core::ptr::addr_of_mut!(WORKER_STACK.0) as usize };
    let stack_top = base.saturating_add(WORKER_STACK_SIZE);
    if sys::thread_create(
        Handle::SELF_PROC,
        worker as *const () as usize,
        stack_top,
        0,
    )
    .is_err()
    {
        println!("s881: getcpu=fail thread-create");
        return 1;
    }
    while !WORKER_DONE.load(Ordering::Acquire) {
        let _ = sys::nanosleep(1_000_000);
    }
    let worker_cpu = WORKER_CPU.load(Ordering::Acquire);
    println!("s881: getcpu main={main_cpu} worker={worker_cpu}");
    if main_cpu != 0 || worker_cpu != 1 {
        println!("s881: getcpu=fail main={main_cpu} worker={worker_cpu}");
        return 1;
    }

    println!("s881: ok");
    0
}
