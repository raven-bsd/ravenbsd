// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S934 timer-deadline fixture.
//!
//! R01: 32 idle timers plus one due timer; the tick examines only the due deadline entry and the
//! registration survives. R03: five consecutive periodic wakeups and an explicit `TIMER_SET`
//! after the expiry wake the same watch. Each role runs in its own process, so the kernel's
//! per-exit evidence delta is the row's exact work.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls; every block documents its contract.

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::event::{EventQueue, EvqEvent, SIGNALED};
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};
use raven_rt::sys::exit;
use raven_rt::sys::{handle_close, map_initfs, nanosleep, syscall2, syscall3};

entry!(main);

/// Cookie of the one due timer among the idle timers.
const COOKIE_DUE: u64 = 0x9340_0001;
/// Cookie of the idle timers that must stay silent.
const COOKIE_IDLE: u64 = 0x9340_0002;
/// Cookie of the periodic and rearmed registration.
const COOKIE_PERIODIC: u64 = 0x9340_0003;
/// Number of idle timers kept armed while one timer expires.
const IDLE_TIMERS: usize = 32;
/// Idle timer deadline, far beyond the test window.
const IDLE_NS: u64 = 60_000_000_000;
/// Expiry of the one timer that must be visited.
const DUE_NS: u64 = 20_000_000;
/// Period of the periodic timer.
const PERIOD_NS: u64 = 20_000_000;
/// One-shot expiry used by the rearm row.
const EXPIRY_NS: u64 = 20_000_000;
/// Time spent past the one-shot expiry before the rearm, so the tick removes its deadline first.
const PAST_EXPIRY_NS: u64 = 80_000_000;
/// New deadline set after the expiry.
const REARM_NS: u64 = 20_000_000;
/// A waiter that must be woken gets this long before the row fails.
const WAKE_TIMEOUT_NS: u64 = 500_000_000;
/// A wait that must not deliver gets this long.
const IDLE_TIMEOUT_NS: u64 = 60_000_000;
/// Consecutive periodic wakeups required by R03.
const ROUNDS: usize = 5;

fn fail(message: &str) -> ! {
    println!("s934: failed {message}");
    exit(1)
}

fn checked(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

fn handle(raw: isize) -> Result<Handle, Errno> {
    u32::try_from(checked(raw)?)
        .map(Handle)
        .map_err(|_| Errno::EINVAL)
}

fn create_timer() -> Result<Handle, Errno> {
    // SAFETY: TIMER_CREATE takes a clock id and a zero flags word.
    handle(unsafe {
        syscall2(
            Syscall::TIMER_CREATE as usize,
            u64::from(raven_abi::types::clock::MONOTONIC) as usize,
            0,
        )
    })
}

fn timer_set(timer: Handle, initial_ns: u64, interval_ns: u64) -> Result<(), Errno> {
    // SAFETY: TIMER_SET takes scalar handle and nanosecond values.
    checked(unsafe {
        syscall3(
            Syscall::TIMER_SET as usize,
            timer.0 as usize,
            initial_ns as usize,
            interval_ns as usize,
        )
    })
    .map(|_| ())
}

/// Arm a timer before it has a watcher, so the attach publishes its deadline without a rearm.
fn arm(timer: Handle, initial_ns: u64, interval_ns: u64) -> Result<(), Errno> {
    timer_set(timer, initial_ns, interval_ns)
}

/// Require exactly one delivered record with `cookie` and `SIGNALED`.
fn expect_wake(
    queue: &EventQueue,
    cookie: u64,
    timeout_ns: u64,
    row: &'static str,
) -> Result<(), &'static str> {
    let mut events = [EvqEvent::default(); 2];
    if queue.wait(&mut events, timeout_ns).map_err(|_| row)? != 1 {
        return Err(row);
    }
    let event = events.first().copied().unwrap_or_default();
    if event.cookie != cookie || event.events & SIGNALED == 0 {
        return Err(row);
    }
    Ok(())
}

/// R01: 32 idle timers plus one due timer; only the due deadline is visited and woken.
fn deadline() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "deadline queue")?;
    let mut idle = [Handle(0); IDLE_TIMERS];
    for slot in &mut idle {
        let timer = create_timer().map_err(|_| "idle timer")?;
        arm(timer, IDLE_NS, 0).map_err(|_| "idle set")?;
        queue
            .add(timer, SIGNALED, COOKIE_IDLE)
            .map_err(|_| "idle add")?;
        *slot = timer;
    }
    let due = create_timer().map_err(|_| "due timer")?;
    arm(due, DUE_NS, 0).map_err(|_| "due set")?;
    queue
        .add(due, SIGNALED, COOKIE_DUE)
        .map_err(|_| "due add")?;
    expect_wake(&queue, COOKIE_DUE, WAKE_TIMEOUT_NS, "due timer wake")?;
    let mut events = [EvqEvent::default(); 2];
    if queue
        .wait(&mut events, IDLE_TIMEOUT_NS)
        .map_err(|_| "idle wait")?
        != 0
    {
        return Err("idle timer fired");
    }
    // Keep every idle handle and its registration alive through the tick that saw the due entry.
    let _ = idle;
    println!("s934: deadline ok");
    Ok(())
}

/// R03: consecutive expiries of a periodic timer wake the blocked waiter every round.
fn periodic() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "periodic queue")?;
    let timer = create_timer().map_err(|_| "periodic timer")?;
    arm(timer, PERIOD_NS, PERIOD_NS).map_err(|_| "periodic set")?;
    queue
        .add(timer, SIGNALED, COOKIE_PERIODIC)
        .map_err(|_| "periodic add")?;
    let mut round = 0usize;
    while round < ROUNDS {
        expect_wake(&queue, COOKIE_PERIODIC, WAKE_TIMEOUT_NS, "periodic wake lost")?;
        round = round.saturating_add(1);
    }
    println!("s934: periodic ok");
    Ok(())
}

/// R03 second row: `TIMER_SET` after the expiry wakes the same surviving registration.
fn rearm() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "rearm queue")?;
    let timer = create_timer().map_err(|_| "rearm timer")?;
    arm(timer, EXPIRY_NS, 0).map_err(|_| "rearm first set")?;
    queue
        .add(timer, SIGNALED, COOKIE_PERIODIC)
        .map_err(|_| "rearm add")?;
    // Let the tick remove the due deadline entry without a waiter, then rearm the registration.
    nanosleep(PAST_EXPIRY_NS).map_err(|_| "rearm sleep")?;
    timer_set(timer, REARM_NS, 0).map_err(|_| "rearm second set")?;
    expect_wake(
        &queue,
        COOKIE_PERIODIC,
        WAKE_TIMEOUT_NS,
        "timer rearm after expiry delivered no wake",
    )?;
    println!("s934: rearm ok");
    Ok(())
}

fn child_role(role: &str) -> i32 {
    let result = match role {
        "deadline" => deadline(),
        "periodic" => periodic(),
        "rearm" => rearm(),
        _ => return 2,
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            println!("s934: failed {message}");
            1
        }
    }
}

fn spawn_role(initfs: &Initfs<'_>, role: &str) -> Result<Handle, SpawnError> {
    let args = ["/init", role];
    spawn(
        initfs,
        "/init",
        &SpawnOptions {
            args: &args,
            env: &[],
        },
    )
}

fn proc_wait(process: Handle) -> Result<i32, Errno> {
    let mut code = -1i32;
    // SAFETY: PROC_WAIT takes a process handle and a writable i32 owned by this stack frame.
    checked(unsafe {
        raven_rt::sys::syscall2(
            Syscall::PROC_WAIT as usize,
            process.0 as usize,
            &mut code as *mut i32 as usize,
        )
    })?;
    Ok(code)
}

fn main(args: raven_rt::Args) -> i32 {
    if let Some(role) = args.get(1) {
        return child_role(role);
    }
    let image = match map_initfs() {
        Ok(image) => image,
        Err(_) => fail("initfs map"),
    };
    let initfs = match Initfs::parse(image) {
        Ok(initfs) => initfs,
        Err(_) => fail("initfs parse"),
    };
    let roles = ["deadline", "periodic", "rearm"];
    for role in roles {
        let child = match spawn_role(&initfs, role) {
            Ok(child) => child,
            Err(error) => {
                println!("s934: failed role spawn {role} {:?}", error);
                exit(1)
            }
        };
        if proc_wait(child).unwrap_or(-1) != 0 {
            fail("role wait");
        }
        let _ = handle_close(child);
    }
    println!("s934: ok");
    0
}
