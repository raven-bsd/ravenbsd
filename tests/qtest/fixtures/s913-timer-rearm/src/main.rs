// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S913 timer-rearm fixture.
//!
//! R01: a periodic timer with a non-zero interval must wake a blocked waiter on consecutive
//! expiries, and an explicit `TIMER_SET` after an expiry must wake it again on the same watch.
//! R02: a cancelled, queue-deleted or handle-closed timer must not fire, and a periodic timer must
//! survive cancellation of an unrelated one.
//!
//! Roles are selected by `argv[1]`; the parent runs each role in its own process so a stale
//! registration cannot leak across the rows.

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
use raven_rt::sys::{handle_close, map_initfs, nanosleep, syscall2, syscall3};
use raven_rt::sys::exit;

entry!(main);

/// Cookie of the periodic registration.
const COOKIE_PERIODIC: u64 = 0x9130_0001;
/// Cookie of the surviving timer in the cancellation row.
const COOKIE_SURVIVOR: u64 = 0x9130_0002;
/// Cookie of the cancelled timer in the cancellation row.
const COOKIE_CANCELLED: u64 = 0x9130_0003;
/// Cookie of the rearmed registration.
const COOKIE_REARMED: u64 = 0x9130_0004;
/// First expiry of the periodic timer.
const FIRST_NS: u64 = 20_000_000;
/// Period of the periodic timer.
const PERIOD_NS: u64 = 20_000_000;
/// One-shot expiry used by the rearm row.
const EXPIRY_NS: u64 = 20_000_000;
/// Time spent past the one-shot expiry before the rearm, so the tick latches it first.
const PAST_EXPIRY_NS: u64 = 80_000_000;
/// New deadline set after the expiry.
const REARM_NS: u64 = 20_000_000;
/// A waiter that must be woken gets this long before the row fails.
const WAKE_TIMEOUT_NS: u64 = 500_000_000;
/// A wait that must not deliver gets this long.
const IDLE_TIMEOUT_NS: u64 = 60_000_000;
/// Consecutive periodic wakeups required by R01.
const ROUNDS: usize = 5;

fn fail(message: &str) -> ! {
    println!("s913: failed {message}");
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

/// R01: consecutive expiries of a periodic timer wake the blocked waiter every round.
fn periodic() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "periodic queue")?;
    let timer = create_timer().map_err(|_| "periodic timer")?;
    queue
        .add(timer, SIGNALED, COOKIE_PERIODIC)
        .map_err(|_| "periodic add")?;
    timer_set(timer, FIRST_NS, PERIOD_NS).map_err(|_| "periodic set")?;
    let mut round = 0usize;
    while round < ROUNDS {
        expect_wake(&queue, COOKIE_PERIODIC, WAKE_TIMEOUT_NS, "periodic wake lost")?;
        round = round.saturating_add(1);
    }
    println!("s913: periodic ok");
    Ok(())
}

/// R01 second row: `TIMER_SET` after the expiry wakes the same surviving registration.
fn rearm() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "rearm queue")?;
    let timer = create_timer().map_err(|_| "rearm timer")?;
    queue
        .add(timer, SIGNALED, COOKIE_REARMED)
        .map_err(|_| "rearm add")?;
    timer_set(timer, EXPIRY_NS, 0).map_err(|_| "rearm first set")?;
    // Let the tick expire the timer without a waiter, so the expiry is latched before the rearm.
    nanosleep(PAST_EXPIRY_NS).map_err(|_| "rearm sleep")?;
    timer_set(timer, REARM_NS, 0).map_err(|_| "rearm second set")?;
    expect_wake(
        &queue,
        COOKIE_REARMED,
        WAKE_TIMEOUT_NS,
        "timer rearm after expiry delivered no wake",
    )?;
    println!("s913: rearm ok");
    Ok(())
}

/// R02: a cancelled timer does not fire; an unrelated periodic timer keeps waking.
fn cancel() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "cancel queue")?;
    let survivor = create_timer().map_err(|_| "survivor timer")?;
    let cancelled = create_timer().map_err(|_| "cancelled timer")?;
    queue
        .add(survivor, SIGNALED, COOKIE_SURVIVOR)
        .map_err(|_| "survivor add")?;
    queue
        .add(cancelled, SIGNALED, COOKIE_CANCELLED)
        .map_err(|_| "cancelled add")?;
    timer_set(survivor, FIRST_NS, PERIOD_NS).map_err(|_| "survivor set")?;
    timer_set(cancelled, FIRST_NS, PERIOD_NS).map_err(|_| "cancelled set")?;
    // Cancellation before either deadline: the cancelled registration must not deliver.
    timer_set(cancelled, 0, 0).map_err(|_| "cancelled disarm")?;
    let mut round = 0usize;
    while round < 2 {
        expect_wake(
            &queue,
            COOKIE_SURVIVOR,
            WAKE_TIMEOUT_NS,
            "cancelled timer fired or the survivor was lost",
        )?;
        round = round.saturating_add(1);
    }
    // No timer is armed now: neither the cancelled one nor the disarmed survivor may fire.
    timer_set(survivor, 0, 0).map_err(|_| "survivor disarm")?;
    let mut events = [EvqEvent::default(); 2];
    if queue.wait(&mut events, IDLE_TIMEOUT_NS).map_err(|_| "cancel idle wait")? != 0 {
        return Err("a cancelled timer fired");
    }
    println!("s913: cancel ok");
    Ok(())
}

/// R02: a queue-deleted registration does not fire.
fn delete() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "delete queue")?;
    let timer = create_timer().map_err(|_| "delete timer")?;
    queue
        .add(timer, SIGNALED, COOKIE_PERIODIC)
        .map_err(|_| "delete add")?;
    timer_set(timer, EXPIRY_NS, PERIOD_NS).map_err(|_| "delete set")?;
    queue.delete(timer).map_err(|_| "delete ctl")?;
    let mut events = [EvqEvent::default(); 2];
    if queue.wait(&mut events, IDLE_TIMEOUT_NS).map_err(|_| "delete wait")? != 0 {
        return Err("queue-deleted timer fired");
    }
    println!("s913: delete ok");
    Ok(())
}

/// R02: a closed timer handle detaches every registration and never fires.
fn close() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "close queue")?;
    let timer = create_timer().map_err(|_| "close timer")?;
    queue
        .add(timer, SIGNALED, COOKIE_PERIODIC)
        .map_err(|_| "close add")?;
    timer_set(timer, EXPIRY_NS, PERIOD_NS).map_err(|_| "close set")?;
    handle_close(timer).map_err(|_| "close handle")?;
    if queue.delete(timer) != Err(Errno::ENOENT) {
        return Err("closed timer kept its registration");
    }
    let mut events = [EvqEvent::default(); 2];
    if queue.wait(&mut events, IDLE_TIMEOUT_NS).map_err(|_| "close wait")? != 0 {
        return Err("closed timer fired");
    }
    println!("s913: close ok");
    Ok(())
}

fn child_role(role: &str) -> i32 {
    let result = match role {
        "periodic" => periodic(),
        "rearm" => rearm(),
        "cancel" => cancel(),
        "delete" => delete(),
        "close" => close(),
        _ => return 2,
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            println!("s913: failed {message}");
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
    let roles = ["periodic", "rearm", "cancel", "delete", "close"];
    for role in roles {
        let child = match spawn_role(&initfs, role) {
            Ok(child) => child,
            Err(error) => {
                println!("s913: failed role spawn {role} {:?}", error);
                exit(1)
            }
        };
        if proc_wait(child).unwrap_or(-1) != 0 {
            fail("role wait");
        }
        let _ = handle_close(child);
    }
    println!("s913: ok");
    0
}
