// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S926 IRQ ready-list fixture.
//!
//! R01: the first activation of a fresh queue's empty ready list happens from the timer
//! interrupt while the waiter is blocked; the kernel prints the ready-list growth around that
//! wait (`s926: wait growth=`), which must be zero.
//! R02: two registrations are activated by the timer interrupt before one wait drains them.
//! R03: closing a handle whose membership the interrupt already queued delivers nothing and
//! detaches the registration; an unrelated queued membership still delivers.
//! R04: a copyout fault on the second record keeps the first record, consumes only its one-shot
//! source and leaves the faulting record queued for the next wait.
//!
//! Roles are selected by `argv[1]`; the parent runs each role in its own process.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls and an unmapped window; every block documents its contract.

use core::mem::size_of;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::event::{EventQueue, EvqEvent, SIGNALED};
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};
use raven_rt::sys::{
    exit, handle_close, map_anonymous, map_initfs, nanosleep, syscall2, syscall3, syscall6, unmap,
};

entry!(main);

/// Cookie of the first-activation registration.
const COOKIE_FIRST: u64 = 0x9260_0001;
/// Cookie of the first simultaneous-activation registration.
const COOKIE_PAIR_A: u64 = 0x9260_0002;
/// Cookie of the second simultaneous-activation registration.
const COOKIE_PAIR_B: u64 = 0x9260_0003;
/// Cookie of the surviving queued registration in the close row.
const COOKIE_CLOSE_A: u64 = 0x9260_0004;
/// Cookie of the closed queued registration.
const COOKIE_CLOSE_B: u64 = 0x9260_0005;
/// Cookie of the first record in the partial-copyout row.
const COOKIE_PARTIAL_A: u64 = 0x9260_0006;
/// Cookie of the faulting record in the partial-copyout row.
const COOKIE_PARTIAL_B: u64 = 0x9260_0007;
/// First-activation deadline: long enough that the waiter blocks before the timer interrupt.
const FIRST_NS: u64 = 50_000_000;
/// Deadline shared by the paired registrations.
const PAIR_NS: u64 = 20_000_000;
/// Deadline shared by the close-row registrations.
const CLOSE_NS: u64 = 20_000_000;
/// Deadline shared by the partial-copyout records.
const PARTIAL_NS: u64 = 20_000_000;
/// Time slept past every deadline so the interrupt activates the memberships before the wait.
const PAST_EXPIRY_NS: u64 = 80_000_000;
/// A wait that must deliver gets this long.
const WAKE_TIMEOUT_NS: u64 = 500_000_000;
/// A wait that must not deliver gets this long.
const IDLE_TIMEOUT_NS: u64 = 60_000_000;
/// Page size for the partial-copyout window.
const PAGE: usize = 4096;

fn fail(message: &str) -> ! {
    println!("s926: failed {message}");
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

fn evq_wait_raw(
    queue: Handle,
    destination: usize,
    max: usize,
    timeout_ns: u64,
) -> Result<usize, Errno> {
    // SAFETY: the caller provides the destination contract for the raw EVQ_WAIT shape.
    checked(unsafe {
        syscall6(
            Syscall::EVQ_WAIT as usize,
            queue.0 as usize,
            destination,
            max,
            timeout_ns as usize,
            0,
            0,
        )
    })
}

fn fields(event: EvqEvent) -> (u64, u32) {
    (event.cookie, event.events)
}

/// R01: the first activation of a fresh queue happens in the timer interrupt while blocked.
fn first_activation() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "first queue")?;
    let timer = create_timer().map_err(|_| "first timer")?;
    queue
        .add(timer, SIGNALED, COOKIE_FIRST)
        .map_err(|_| "first add")?;
    // The registration is published and probed while the timer is disarmed, so the first
    // activation is the timer interrupt that fires while the wait below is blocked.
    timer_set(timer, FIRST_NS, 0).map_err(|_| "first set")?;
    let mut events = [EvqEvent::default(); 1];
    if queue
        .wait(&mut events, WAKE_TIMEOUT_NS)
        .map_err(|_| "first wait")?
        != 1
        || fields(events[0]) != (COOKIE_FIRST, SIGNALED)
    {
        return Err("first IRQ activation did not deliver");
    }
    println!("s926: irq first ok");
    Ok(())
}

/// R02: two registrations are activated before one wait drains both.
fn simultaneous() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "pair queue")?;
    let first = create_timer().map_err(|_| "pair timer a")?;
    let second = create_timer().map_err(|_| "pair timer b")?;
    queue
        .add(first, SIGNALED, COOKIE_PAIR_A)
        .map_err(|_| "pair add a")?;
    queue
        .add(second, SIGNALED, COOKIE_PAIR_B)
        .map_err(|_| "pair add b")?;
    timer_set(first, PAIR_NS, 0).map_err(|_| "pair set a")?;
    timer_set(second, PAIR_NS, 0).map_err(|_| "pair set b")?;
    // Both timer interrupts activate their membership before the wait observes the queue.
    nanosleep(PAST_EXPIRY_NS).map_err(|_| "pair sleep")?;
    let mut events = [EvqEvent::default(); 2];
    if queue
        .wait(&mut events, WAKE_TIMEOUT_NS)
        .map_err(|_| "pair wait")?
        != 2
    {
        return Err("simultaneous activation lost a registration");
    }
    let mut seen_a = false;
    let mut seen_b = false;
    for event in events {
        match fields(event) {
            (COOKIE_PAIR_A, SIGNALED) => seen_a = true,
            (COOKIE_PAIR_B, SIGNALED) => seen_b = true,
            _ => return Err("simultaneous activation delivered the wrong record"),
        }
    }
    if !seen_a || !seen_b {
        return Err("simultaneous activation missed a registration");
    }
    println!("s926: irq pair ok");
    Ok(())
}

/// R03: closing a queued membership after the interrupt activation removes it without
/// disturbing the other queued membership.
fn close_queued() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "close queue")?;
    let survivor = create_timer().map_err(|_| "close timer a")?;
    let closed = create_timer().map_err(|_| "close timer b")?;
    queue
        .add(survivor, SIGNALED, COOKIE_CLOSE_A)
        .map_err(|_| "close add a")?;
    queue
        .add(closed, SIGNALED, COOKIE_CLOSE_B)
        .map_err(|_| "close add b")?;
    timer_set(survivor, CLOSE_NS, 0).map_err(|_| "close set a")?;
    timer_set(closed, CLOSE_NS, 0).map_err(|_| "close set b")?;
    // Let the timer interrupt queue both memberships before the handle is closed.
    nanosleep(PAST_EXPIRY_NS).map_err(|_| "close sleep")?;
    handle_close(closed).map_err(|_| "close handle")?;
    if queue.delete(closed) != Err(Errno::ENOENT) {
        return Err("closed handle kept its queued registration");
    }
    let mut events = [EvqEvent::default(); 2];
    if queue
        .wait(&mut events, WAKE_TIMEOUT_NS)
        .map_err(|_| "close wait")?
        != 1
        || fields(events[0]) != (COOKIE_CLOSE_A, SIGNALED)
    {
        return Err("close removed the wrong queued membership");
    }
    println!("s926: irq close ok");
    Ok(())
}

/// R04: the second record faults during copyout; the first record is delivered and its one-shot
/// source consumed, the faulting record stays queued for the next wait.
fn partial_copy() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "partial queue")?;
    let first = create_timer().map_err(|_| "partial timer a")?;
    let second = create_timer().map_err(|_| "partial timer b")?;
    queue
        .add(first, SIGNALED, COOKIE_PARTIAL_A)
        .map_err(|_| "partial add a")?;
    queue
        .add(second, SIGNALED, COOKIE_PARTIAL_B)
        .map_err(|_| "partial add b")?;
    timer_set(first, PARTIAL_NS, 0).map_err(|_| "partial set a")?;
    timer_set(second, PARTIAL_NS, 0).map_err(|_| "partial set b")?;
    // Both interrupts queue their membership before the faulting wait.
    nanosleep(PAST_EXPIRY_NS).map_err(|_| "partial sleep")?;
    let base = map_anonymous(2 * PAGE).map_err(|_| "partial map")?;
    unmap(Handle::SELF_PROC, base.saturating_add(PAGE), PAGE).map_err(|_| "partial unmap")?;
    let address = base
        .saturating_add(PAGE)
        .saturating_sub(size_of::<EvqEvent>());
    if evq_wait_raw(queue.handle(), address, 2, WAKE_TIMEOUT_NS) != Err(Errno::EFAULT) {
        return Err("partial copyout did not fault");
    }
    // SAFETY: `address` is the last record of the mapped first page.
    let delivered = unsafe { *(address as *const EvqEvent) };
    if fields(delivered) != (COOKIE_PARTIAL_A, SIGNALED) {
        return Err("partial copyout lost the first record");
    }
    // The first record's one-shot source was consumed; the faulting record is still queued.
    let mut events = [EvqEvent::default(); 2];
    if queue
        .wait(&mut events, WAKE_TIMEOUT_NS)
        .map_err(|_| "partial drain")?
        != 1
        || fields(events[0]) != (COOKIE_PARTIAL_B, SIGNALED)
    {
        return Err("partial copyout did not keep the faulting record");
    }
    // Both one-shot sources have been consumed; the stale level entry is dropped without
    // delivering a third record.
    if queue
        .wait(&mut events, IDLE_TIMEOUT_NS)
        .map_err(|_| "partial idle")?
        != 0
    {
        return Err("partial copyout repeated a consumed record");
    }
    println!("s926: irq partial ok");
    Ok(())
}

fn child_role(role: &str) -> i32 {
    let result = match role {
        "first" => first_activation(),
        "pair" => simultaneous(),
        "close" => close_queued(),
        "partial" => partial_copy(),
        _ => return 2,
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            println!("s926: failed {message}");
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
        syscall2(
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
    // `first` runs first so its wait spans the first timer-IRQ activation of a fresh queue.
    let roles = ["first", "pair", "close", "partial"];
    for role in roles {
        let child = match spawn_role(&initfs, role) {
            Ok(child) => child,
            Err(error) => {
                println!("s926: failed role spawn {role} {:?}", error);
                exit(1)
            }
        };
        if proc_wait(child).unwrap_or(-1) != 0 {
            fail("role wait");
        }
        let _ = handle_close(child);
    }
    println!("s926: ok");
    0
}
