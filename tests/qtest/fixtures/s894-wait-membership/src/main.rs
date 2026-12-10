// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S894 wait-membership fixture.
//!
//! Drives the raw futex, thread and memory syscalls to prove the kernel unlinks the
//! exact waiter: a normal wake, timeout, kick and thread exit complete exactly once;
//! requeue racing wake/timeout neither duplicates nor loses a waiter; a private and
//! a shared unmap find their own blocked waiter; and the final process exit leaves
//! one blocked futex waiter for the terminal handoff. The kernel prints the
//! `s894:` membership counters selected by `s194-trace=1`.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use raven_abi::errno::Errno;
use raven_abi::syscall::{PROC_SIGQUEUE, SIGACTION, Syscall};
use raven_abi::sysinfo::SysInfo;
use raven_abi::types::{Handle, clock, futex, prot};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys;

entry!(main);

const PAGE: usize = 4096;
const STACK_LEN: usize = 16 * 1024;
const ARM_SPINS: u32 = 20_000;
const LATENCY_ROUNDS: usize = 200;
const REQUEUE_WAITERS: usize = 4;
const REQUEUE_ROUNDS: u32 = 64;
/// SIGUSR1, with a caught no-op handler, interrupts the blocked waiter.
const SIGUSR1: u32 = 10;

/// The Raven private 40-byte `SIGACTION` request (C19).
#[repr(C)]
struct SigAction {
    handler: u64,
    mask: [u64; 2],
    flags: u32,
    _pad: u32,
    restorer: u64,
}

const _: () = assert!(core::mem::size_of::<SigAction>() == 40);

extern "C" fn signal_handler(_signo: i32) {}

static READY: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
static DONE: AtomicU32 = AtomicU32::new(0);
static RESULT: AtomicUsize = AtomicUsize::new(usize::MAX);
static WAKE_WORD: AtomicU32 = AtomicU32::new(0);
static KICK_WORD: AtomicU32 = AtomicU32::new(0);
static PING: AtomicU32 = AtomicU32::new(0);
static PONG: AtomicU32 = AtomicU32::new(0);
static SOURCE: AtomicU32 = AtomicU32::new(0);
static TARGET: AtomicU32 = AtomicU32::new(0);
static WOKEN: AtomicU32 = AtomicU32::new(0);
static TIMED_OUT: AtomicU32 = AtomicU32::new(0);
static RANGE_ADDR: AtomicUsize = AtomicUsize::new(0);

const ERR_AGAIN: usize = Errno::EAGAIN.0 as usize;
const ERR_FAULT: usize = Errno::EFAULT.0 as usize;
const ERR_INTR: usize = Errno::EINTR.0 as usize;
const ERR_TIMEDOUT: usize = Errno::ETIMEDOUT.0 as usize;

fn spawn(entry: extern "C" fn(usize) -> !, arg: usize) -> Result<Handle, Errno> {
    let stack = sys::map_anonymous(STACK_LEN)?;
    sys::thread_create(
        Handle::SELF_PROC,
        entry as *const () as usize,
        stack.saturating_add(STACK_LEN),
        arg,
    )
}

fn wait_word(address: usize, expected: u32, timeout_ns: Option<u64>) -> Result<(), Errno> {
    // SAFETY: the caller passes the address of a live `AtomicU32` in a mapped page.
    let word = unsafe { &*(address as *const AtomicU32) };
    sys::futex_wait(word, expected, timeout_ns)
}

fn wake_word(address: usize, count: u32) -> Result<usize, Errno> {
    // SAFETY: the caller passes the address of a live `AtomicU32` in a mapped page.
    let word = unsafe { &*(address as *const AtomicU32) };
    sys::futex_wake(word, count)
}

fn requeue(source: usize, wake: u32, max: u32, target: usize) -> isize {
    // SAFETY: both words live in mapped pages and the register convention is the native ABI.
    unsafe {
        sys::syscall6(
            Syscall::FUTEX as usize,
            source,
            (futex::REQUEUE | futex::PRIVATE) as usize,
            wake as usize,
            max as usize,
            target,
            0,
        )
    }
}

fn install_signal_handler(signo: u32) -> isize {
    let action = SigAction {
        handler: signal_handler as *const () as u64,
        mask: [0; 2],
        flags: 0,
        _pad: 0,
        restorer: 0,
    };
    // SAFETY: SIGACTION copies the live 40-byte request; the handler is a valid user entry.
    unsafe {
        sys::syscall3(
            SIGACTION,
            signo as usize,
            &action as *const SigAction as usize,
            0,
        )
    }
}

fn proc_sigqueue(signo: u32) -> isize {
    // SAFETY: PROC_SIGQUEUE takes scalar pid, signal number and value.
    unsafe { sys::syscall3(PROC_SIGQUEUE, 0, signo as usize, 0) }
}

fn errno_of(result: Result<(), Errno>) -> usize {
    match result {
        Ok(()) => 0,
        Err(error) => error.0 as usize,
    }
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

fn ready(index: usize) {
    READY[index].store(1, Ordering::Release);
}

fn await_ready(index: usize) -> bool {
    let mut spin = 0u32;
    while READY[index].load(Ordering::Acquire) == 0 && spin < ARM_SPINS {
        sys::yield_now();
        spin = spin.saturating_add(1);
    }
    READY[index].load(Ordering::Acquire) != 0
}

fn wait_done(count: u32) -> u32 {
    let mut spin = 0u32;
    while DONE.load(Ordering::Acquire) < count && spin < 4_000 {
        sys::nanosleep(1_000_000).ok();
        spin = spin.saturating_add(1);
    }
    DONE.load(Ordering::Acquire)
}

fn percentile(samples: &mut [u64], percent: usize) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    let mut index = 1usize;
    while index < samples.len() {
        let value = samples[index];
        let mut hole = index;
        while hole > 0 && samples[hole - 1] > value {
            samples[hole] = samples[hole - 1];
            hole -= 1;
        }
        samples[hole] = value;
        index += 1;
    }
    let rank = (samples.len() - 1).saturating_mul(percent) / 100;
    samples[rank] / 1_000
}

extern "C" fn wake_waiter(_arg: usize) -> ! {
    ready(0);
    let result = wait_word(&WAKE_WORD as *const AtomicU32 as usize, 0, None);
    RESULT.store(errno_of(result), Ordering::Release);
    DONE.fetch_add(1, Ordering::Release);
    sys::thread_exit(0)
}

extern "C" fn ping_waiter(_arg: usize) -> ! {
    let mut round = 0usize;
    while round < LATENCY_ROUNDS {
        let result = wait_word(&PING as *const AtomicU32 as usize, 0, None);
        if errno_of(result) != 0 && errno_of(result) != ERR_AGAIN {
            RESULT.store(errno_of(result), Ordering::Release);
            DONE.fetch_add(1, Ordering::Release);
            sys::thread_exit(1)
        }
        PING.store(0, Ordering::Release);
        PONG.store(1, Ordering::Release);
        let _ = wake_word(&PONG as *const AtomicU32 as usize, 1);
        round += 1;
    }
    DONE.fetch_add(1, Ordering::Release);
    sys::thread_exit(0)
}

extern "C" fn kick_waiter(_arg: usize) -> ! {
    ready(1);
    let result = wait_word(&KICK_WORD as *const AtomicU32 as usize, 0, None);
    RESULT.store(errno_of(result), Ordering::Release);
    DONE.fetch_add(1, Ordering::Release);
    sys::thread_exit(0)
}

extern "C" fn timeout_waiter(_arg: usize) -> ! {
    ready(2);
    let result = wait_word(&KICK_WORD as *const AtomicU32 as usize, 0, Some(40_000_000));
    RESULT.store(errno_of(result), Ordering::Release);
    DONE.fetch_add(1, Ordering::Release);
    sys::thread_exit(0)
}

extern "C" fn requeue_waiter_0(_arg: usize) -> ! {
    requeue_waiter(3)
}

extern "C" fn requeue_waiter_1(_arg: usize) -> ! {
    requeue_waiter(4)
}

extern "C" fn requeue_waiter_2(_arg: usize) -> ! {
    requeue_waiter(5)
}

extern "C" fn requeue_waiter_3(_arg: usize) -> ! {
    requeue_waiter(6)
}

fn requeue_waiter(index: usize) -> ! {
    ready(index);
    let result = wait_word(&SOURCE as *const AtomicU32 as usize, 0, Some(250_000_000));
    match result {
        Ok(()) => {
            WOKEN.fetch_add(1, Ordering::Release);
        }
        Err(error) if error.0 as usize == ERR_TIMEDOUT => {
            TIMED_OUT.fetch_add(1, Ordering::Release);
        }
        Err(error) => {
            RESULT.store(error.0 as usize, Ordering::Release);
        }
    }
    DONE.fetch_add(1, Ordering::Release);
    sys::thread_exit(0)
}

extern "C" fn range_waiter(_arg: usize) -> ! {
    let address = RANGE_ADDR.load(Ordering::Acquire);
    ready(7);
    let result = wait_word(address, 0, None);
    RESULT.store(errno_of(result), Ordering::Release);
    DONE.fetch_add(1, Ordering::Release);
    sys::thread_exit(0)
}

fn test_normal_wake() -> bool {
    DONE.store(0, Ordering::Release);
    RESULT.store(usize::MAX, Ordering::Release);
    let Ok(_thread) = spawn(wake_waiter, 0) else {
        println!("s894: fail spawn wake");
        return false;
    };
    if !await_ready(0) {
        println!("s894: fail wake not ready");
        return false;
    }
    sys::nanosleep(20_000_000).ok();
    WAKE_WORD.store(1, Ordering::Release);
    let count = wake_word(&WAKE_WORD as *const AtomicU32 as usize, 1).unwrap_or(usize::MAX);
    let done = wait_done(1);
    let result = RESULT.load(Ordering::Acquire);
    if count != 1 || done != 1 || result != 0 {
        println!("s894: fail wake count={count} done={done} result={result}");
        return false;
    }
    println!("s894: wake ok count=1 result=0");
    true
}

fn test_pingpong() -> bool {
    DONE.store(0, Ordering::Release);
    RESULT.store(usize::MAX, Ordering::Release);
    let Ok(_thread) = spawn(ping_waiter, 0) else {
        println!("s894: fail spawn ping");
        return false;
    };
    let mut samples = [0u64; LATENCY_ROUNDS];
    let mut round = 0usize;
    while round < LATENCY_ROUNDS {
        PING.store(1, Ordering::Release);
        let _ = wake_word(&PING as *const AtomicU32 as usize, 1);
        let start = now_ns();
        let result = wait_word(&PONG as *const AtomicU32 as usize, 0, None);
        samples[round] = now_ns().saturating_sub(start);
        let code = errno_of(result);
        if code != 0 && code != ERR_AGAIN {
            println!("s894: fail ping round={round} result={code}");
            return false;
        }
        PONG.store(0, Ordering::Release);
        round += 1;
    }
    let done = wait_done(1);
    let result = RESULT.load(Ordering::Acquire);
    if done != 1 || result != usize::MAX {
        println!("s894: fail ping done={done} result={result}");
        return false;
    }
    let p50 = percentile(&mut samples, 50);
    let p95 = percentile(&mut samples, 95);
    let p99 = percentile(&mut samples, 99);
    println!("s894: pingpong ok rounds={LATENCY_ROUNDS} p50_us={p50} p95_us={p95} p99_us={p99}");
    true
}

fn test_signal_and_timeout() -> bool {
    if install_signal_handler(SIGUSR1) != 0 {
        println!("s894: fail sigaction");
        return false;
    }
    DONE.store(0, Ordering::Release);
    RESULT.store(usize::MAX, Ordering::Release);
    if spawn(kick_waiter, 0).is_err() {
        println!("s894: fail spawn signal");
        return false;
    }
    if !await_ready(1) {
        println!("s894: fail signal not ready");
        return false;
    }
    sys::nanosleep(20_000_000).ok();
    if proc_sigqueue(SIGUSR1) != 0 {
        println!("s894: fail signal syscall");
        return false;
    }
    let done = wait_done(1);
    let result = RESULT.load(Ordering::Acquire);
    if done != 1 || result != ERR_INTR {
        println!("s894: fail signal done={done} result={result}");
        return false;
    }
    println!("s894: signal ok result={result}");

    DONE.store(0, Ordering::Release);
    RESULT.store(usize::MAX, Ordering::Release);
    if spawn(timeout_waiter, 0).is_err() {
        println!("s894: fail spawn timeout");
        return false;
    }
    if !await_ready(2) {
        println!("s894: fail timeout not ready");
        return false;
    }
    let done = wait_done(1);
    let result = RESULT.load(Ordering::Acquire);
    if done != 1 || result != ERR_TIMEDOUT {
        println!("s894: fail timeout done={done} result={result}");
        return false;
    }
    println!("s894: timeout ok result={result}");
    true
}

fn test_requeue_race() -> bool {
    DONE.store(0, Ordering::Release);
    WOKEN.store(0, Ordering::Release);
    TIMED_OUT.store(0, Ordering::Release);
    RESULT.store(usize::MAX, Ordering::Release);
    let mut spawned = 0u32;
    for (index, entry) in [
        requeue_waiter_0 as extern "C" fn(usize) -> !,
        requeue_waiter_1,
        requeue_waiter_2,
        requeue_waiter_3,
    ]
    .iter()
    .enumerate()
    {
        if spawn(*entry, 0).is_err() {
            println!("s894: fail spawn requeue index={index}");
            return false;
        }
        spawned = spawned.saturating_add(1);
    }
    if spawned as usize != REQUEUE_WAITERS {
        println!("s894: fail requeue spawn count={spawned}");
        return false;
    }
    let mut index = 3usize;
    while index < 3 + REQUEUE_WAITERS {
        if !await_ready(index) {
            println!("s894: fail requeue not ready index={index}");
            return false;
        }
        index += 1;
    }
    sys::nanosleep(30_000_000).ok();
    let mut wakes = 0usize;
    let mut round = 0u32;
    while round < REQUEUE_ROUNDS {
        let _ = requeue(
            &SOURCE as *const AtomicU32 as usize,
            0,
            1,
            &TARGET as *const AtomicU32 as usize,
        );
        wakes =
            wakes.saturating_add(wake_word(&TARGET as *const AtomicU32 as usize, 1).unwrap_or(0));
        wakes =
            wakes.saturating_add(wake_word(&SOURCE as *const AtomicU32 as usize, 1).unwrap_or(0));
        sys::yield_now();
        round += 1;
    }
    let mut sweep = 0u32;
    while sweep < 8 {
        wakes =
            wakes.saturating_add(wake_word(&TARGET as *const AtomicU32 as usize, 4).unwrap_or(0));
        wakes =
            wakes.saturating_add(wake_word(&SOURCE as *const AtomicU32 as usize, 4).unwrap_or(0));
        sweep += 1;
    }
    let done = wait_done(REQUEUE_WAITERS as u32);
    let woken = WOKEN.load(Ordering::Acquire);
    let timed_out = TIMED_OUT.load(Ordering::Acquire);
    let result = RESULT.load(Ordering::Acquire);
    if done != REQUEUE_WAITERS as u32
        || result != usize::MAX
        || woken.saturating_add(timed_out) != REQUEUE_WAITERS as u32
        || wakes != woken as usize
    {
        println!(
            "s894: fail requeue done={done} woke={woken} timedout={timed_out} wakes={wakes} result={result}"
        );
        return false;
    }
    println!(
        "s894: requeue ok waiters={REQUEUE_WAITERS} woke={woken} timedout={timed_out} done={done}"
    );
    true
}

fn test_private_range() -> bool {
    let Ok(page) = sys::map_anonymous(PAGE) else {
        println!("s894: fail private map");
        return false;
    };
    RANGE_ADDR.store(page, Ordering::Release);
    READY[7].store(0, Ordering::Release);
    DONE.store(0, Ordering::Release);
    RESULT.store(usize::MAX, Ordering::Release);
    if spawn(range_waiter, 0).is_err() {
        println!("s894: fail spawn private range");
        return false;
    }
    if !await_ready(7) {
        println!("s894: fail private range not ready");
        return false;
    }
    sys::nanosleep(20_000_000).ok();
    if sys::unmap(Handle::SELF_PROC, page, PAGE).is_err() {
        println!("s894: fail private unmap");
        return false;
    }
    let done = wait_done(1);
    let result = RESULT.load(Ordering::Acquire);
    if done != 1 || result != ERR_FAULT {
        println!("s894: fail private range done={done} result={result}");
        return false;
    }
    println!("s894: private-range ok result={result}");
    true
}

fn test_shared_range() -> bool {
    // SAFETY: MEMOBJ_CREATE takes a page-aligned length and zero flags.
    let object = match unsafe { sys::syscall2(Syscall::MEMOBJ_CREATE as usize, PAGE, 0) } {
        raw if raw < 0 => {
            println!("s894: fail shared memobj");
            return false;
        }
        raw => Handle(raw as u32),
    };
    let Ok(page) = sys::map_object(object, 0, PAGE, prot::READ | prot::WRITE, true) else {
        println!("s894: fail shared map");
        return false;
    };
    RANGE_ADDR.store(page, Ordering::Release);
    READY[7].store(0, Ordering::Release);
    DONE.store(0, Ordering::Release);
    RESULT.store(usize::MAX, Ordering::Release);
    if spawn(range_waiter, 0).is_err() {
        println!("s894: fail spawn shared range");
        return false;
    }
    if !await_ready(7) {
        println!("s894: fail shared range not ready");
        return false;
    }
    sys::nanosleep(20_000_000).ok();
    if sys::unmap(Handle::SELF_PROC, page, PAGE).is_err() {
        println!("s894: fail shared unmap");
        return false;
    }
    let done = wait_done(1);
    let result = RESULT.load(Ordering::Acquire);
    if done != 1 || result != ERR_FAULT {
        println!("s894: fail shared range done={done} result={result}");
        return false;
    }
    println!("s894: shared-range ok result={result}");
    true
}

fn wait_for_process_exit_waiter() -> bool {
    RANGE_ADDR.store(&KICK_WORD as *const AtomicU32 as usize, Ordering::Release);
    READY[7].store(0, Ordering::Release);
    DONE.store(0, Ordering::Release);
    RESULT.store(usize::MAX, Ordering::Release);
    if spawn(range_waiter, 0).is_err() {
        println!("s894: fail spawn exit waiter");
        return false;
    }
    if !await_ready(7) {
        println!("s894: fail exit waiter not ready");
        return false;
    }
    sys::nanosleep(30_000_000).ok();
    println!("s894: process-exit waiter blocked");
    true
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
        println!("s894: fail sysinfo");
        return 1;
    }
    println!(
        "s894: start cpus={} conf={}",
        info.cpus_online, info.cpus_conf
    );
    if !test_normal_wake() {
        return 1;
    }
    if !test_pingpong() {
        return 1;
    }
    if !test_signal_and_timeout() {
        return 1;
    }
    if !test_requeue_race() {
        return 1;
    }
    if !test_private_range() {
        return 1;
    }
    if !test_shared_range() {
        return 1;
    }
    if !wait_for_process_exit_waiter() {
        return 1;
    }
    0
}
