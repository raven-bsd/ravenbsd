// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S905 futex wait-record fixture.
//!
//! Spawns many waiters, each blocked on its own private futex word, then wakes them in
//! reverse address order and measures the wake-to-run latency. Independent words must
//! hash to independent buckets; `s905-trace=1` makes the kernel print the wake bucket
//! occupancy and queue inspections at process teardown.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::sysinfo::SysInfo;
use raven_abi::types::{Handle, clock};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const FUTEXES: usize = 32;
const STACK_LEN: usize = 16 * 1024;
const WAIT_TIMEOUT_NS: u64 = 2_000_000_000;
const ARM_SPINS: u32 = 2_000_000;

static WORDS: [AtomicU32; FUTEXES] = [const { AtomicU32::new(0) }; FUTEXES];
static READY: [AtomicU32; FUTEXES] = [const { AtomicU32::new(0) }; FUTEXES];
static DONE: [AtomicU32; FUTEXES] = [const { AtomicU32::new(0) }; FUTEXES];
static LOST: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

fn spawn(entry: extern "C" fn(usize) -> !, arg: usize) -> Result<Handle, Errno> {
    let stack = sys::map_anonymous(STACK_LEN)?;
    sys::thread_create(
        Handle::SELF_PROC,
        entry as *const () as usize,
        stack.saturating_add(STACK_LEN),
        arg,
    )
}

fn wait_word(address: usize, expected: u32, timeout_ns: u64) -> Result<(), Errno> {
    // SAFETY: the caller passes the address of a live `AtomicU32` in a mapped page.
    let word = unsafe { &*(address as *const AtomicU32) };
    sys::futex_wait(word, expected, Some(timeout_ns))
}

fn wake_word(address: usize, count: u32) -> Result<usize, Errno> {
    // SAFETY: the caller passes the address of a live `AtomicU32` in a mapped page.
    let word = unsafe { &*(address as *const AtomicU32) };
    sys::futex_wake(word, count)
}

fn now_ns() -> u64 {
    match sys::clock_get(clock::MONOTONIC) {
        Ok(ts) => {
            let seconds = if ts.tv_sec < 0 { 0 } else { ts.tv_sec as u64 };
            let nanos = if ts.tv_nsec < 0 { 0 } else { ts.tv_nsec as u64 };
            seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
        }
        Err(_) => 0,
    }
}

fn word_address(index: usize) -> usize {
    core::ptr::addr_of!(WORDS[index]) as usize
}

extern "C" fn waiter(index: usize) -> ! {
    READY[index].store(1, Ordering::Release);
    let address = word_address(index);
    let result = wait_word(address, 0, WAIT_TIMEOUT_NS);
    if !matches!(result, Ok(()) | Err(Errno::EAGAIN)) || WORDS[index].load(Ordering::Acquire) != 1 {
        LOST.fetch_add(1, Ordering::AcqRel);
    }
    DONE[index].store(1, Ordering::Release);
    sys::thread_exit(0)
}

fn percentile(samples: &mut [u64], percent: usize) -> u64 {
    let mut index = 1usize;
    while index < samples.len() {
        let value = samples[index];
        let mut hole = index;
        while hole > 0 && samples[hole - 1] > value {
            samples[hole] = samples[hole - 1];
            hole -= 1;
        }
        samples[hole] = value;
        index = index.saturating_add(1);
    }
    let rank = samples.len().saturating_sub(1).saturating_mul(percent) / 100;
    samples[rank] / 1_000
}

fn main(_args: raven_rt::Args) -> i32 {
    let mut info = SysInfo::default();
    // SAFETY: SYSINFO writes one `SysInfo` into the valid `&mut info` pointer.
    let raw = unsafe {
        sys::syscall2(
            raven_abi::syscall::SYSINFO,
            &mut info as *mut SysInfo as usize,
            0,
        )
    };
    if raw < 0 {
        println!("s905: fail sysinfo");
        return 1;
    }
    println!(
        "s905: start futexes={FUTEXES} cpus={} conf={}",
        info.cpus_online, info.cpus_conf
    );

    let mut spawned = 0usize;
    while spawned < FUTEXES {
        if spawn(waiter, spawned).is_err() {
            println!("s905: fail spawn index={spawned}");
            return 1;
        }
        spawned = spawned.saturating_add(1);
    }

    let mut index = 0usize;
    while index < FUTEXES {
        let mut spin = 0u32;
        while READY[index].load(Ordering::Acquire) == 0 && spin < ARM_SPINS {
            sys::yield_now();
            spin = spin.saturating_add(1);
        }
        if READY[index].load(Ordering::Acquire) == 0 {
            println!("s905: fail not-ready index={index}");
            return 1;
        }
        index = index.saturating_add(1);
    }
    // Let every waiter reach the futex queue before the first wake.
    sys::nanosleep(100_000_000).ok();

    let mut samples = [0u64; FUTEXES];
    let mut step = 0usize;
    while step < FUTEXES {
        let current = FUTEXES.saturating_sub(1).saturating_sub(step);
        let address = word_address(current);
        let started = now_ns();
        WORDS[current].store(1, Ordering::Release);
        match wake_word(address, 1) {
            Ok(1) => {}
            _ => {
                LOST.fetch_add(1, Ordering::AcqRel);
            }
        }
        let mut spin = 0u32;
        while DONE[current].load(Ordering::Acquire) == 0 && spin < ARM_SPINS {
            sys::yield_now();
            spin = spin.saturating_add(1);
        }
        if DONE[current].load(Ordering::Acquire) == 0 {
            LOST.fetch_add(1, Ordering::AcqRel);
        }
        samples[step] = now_ns().saturating_sub(started);
        step = step.saturating_add(1);
    }

    let p50 = percentile(&mut samples, 50);
    let p95 = percentile(&mut samples, 95);
    let p99 = percentile(&mut samples, 99);
    let lost = LOST.load(Ordering::Acquire);
    let failed = FAILED.load(Ordering::Acquire);
    println!("s905: latency futexes={FUTEXES} p50_us={p50} p95_us={p95} p99_us={p99} lost={lost}");
    if lost != 0 || failed != 0 {
        println!("s905: fail lost={lost} failed={failed}");
        return 1;
    }
    println!("s905: done");
    0
}
