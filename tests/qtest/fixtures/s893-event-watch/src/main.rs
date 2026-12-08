// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S893 event-watch fixture.
//!
//! R01/R02: one pipe read end is registered in two queues owned by one process. Both blocked
//! waiters must wake, neither registration aliases the other, `DEL` removes only the selected
//! queue's registration, and a handle close removes every registration for that handle.
//! R03: a writer/waiter handshake runs 500 transitions across the snapshot/sleep boundary.
//! R04: 32 unrelated subscriptions plus one source in two queues; the signal must examine only
//! the two matching registrations (the kernel prints the exact counts at process exit).
//! R05: 30 idle timers at 60 s plus one expired and one cancelled timer; the tick must visit only
//! the expired timer's registration.
//!
//! Roles are selected by `argv[1]`; each role exits through the kernel process-exit hook, whose
//! `s893: exit` line carries that role's registration and timer counts.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls and thread entry points; every block documents its contract.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::event::{EventQueue, EvqEvent, READABLE, SIGNALED};
use raven_rt::pipe::pipe;
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};
use raven_rt::sys::{handle_close, map_initfs, nanosleep, read, syscall2, write};
use raven_rt::thread;

entry!(main);

/// Cookie of the first queue in the two-queue scenario.
const COOKIE_A: u64 = 0x8930_0001;
/// Cookie of the second queue in the two-queue scenario.
const COOKIE_B: u64 = 0x8930_0002;
/// A waiter that must be woken gets this long before the row fails.
const WOKEN_TIMEOUT_NS: u64 = 500_000_000;
/// A wait that must not deliver gets this long.
const IDLE_TIMEOUT_NS: u64 = 20_000_000;
/// Set-up pause so the waiter threads are blocked before the transition.
const SETTLE_NS: u64 = 10_000_000;
/// Expiry of the observed and the cancelled timer.
const TIMER_NS: u64 = 300_000_000;
/// Expiry of the unrelated idle timers.
const IDLE_TIMER_NS: u64 = 60_000_000_000;
/// Wait for the observed timer once it is armed.
const TIMER_WAIT_NS: u64 = 3_000_000_000;
/// Unrelated idle registrations in the per-source scenario.
const UNRELATED: usize = 32;
/// Unrelated idle timers in the deadline scenario.
const IDLE_TIMERS: usize = 30;
/// Snapshot/sleep handshake rounds.
const ROUNDS: usize = 500;
/// Thread stack size.
const STACK_SIZE: usize = 16 * 1024;

/// Queue handles and results for up to two blocked waiters.
static WAIT_QUEUE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static WAIT_COOKIE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static WAIT_EVENTS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static WAIT_STATUS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// Data and ack pipe handles for the ready-before-sleep handshake.
static READY_WRITE: AtomicU32 = AtomicU32::new(0);
static READY_ACK_READ: AtomicU32 = AtomicU32::new(0);
static READY_WRITER_DONE: AtomicBool = AtomicBool::new(false);

fn fail(message: &str) -> ! {
    println!("s893: failed {message}");
    raven_rt::sys::exit(1)
}

fn checked(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

fn handle(raw: isize) -> Result<Handle, Errno> {
    u32::try_from(checked(raw)?)
        .map(Handle)
        .map_err(|_| Errno::EINVAL)
}

fn evq_wait(queue: Handle, out: &mut [EvqEvent], timeout_ns: u64) -> Result<usize, Errno> {
    // SAFETY: `out` is a live writable slice and the kernel validates its length.
    checked(unsafe {
        raven_rt::sys::syscall6(
            Syscall::EVQ_WAIT as usize,
            queue.0 as usize,
            out.as_mut_ptr() as usize,
            out.len(),
            timeout_ns as usize,
            0,
            0,
        )
    })
}

fn create_timer() -> Result<Handle, Errno> {
    // SAFETY: TIMER_CREATE takes a clock id and a zero flags word.
    handle(unsafe {
        syscall2(Syscall::TIMER_CREATE as usize, u64::from(raven_abi::types::clock::MONOTONIC) as usize, 0)
    })
}

fn timer_set(timer: Handle, initial_ns: u64, interval_ns: u64) -> Result<(), Errno> {
    // SAFETY: TIMER_SET takes scalar handle and nanosecond values.
    checked(unsafe {
        raven_rt::sys::syscall3(
            Syscall::TIMER_SET as usize,
            timer.0 as usize,
            initial_ns as usize,
            interval_ns as usize,
        )
    })
    .map(|_| ())
}

/// One blocked waiter: records the delivered record in its slot.
fn waiter(slot: usize) {
    let Some(queue) = WAIT_QUEUE.get(slot).map(|value| Handle(value.load(Ordering::Acquire)))
    else {
        return;
    };
    let Some(status) = WAIT_STATUS.get(slot) else {
        return;
    };
    let mut events = [EvqEvent::default(); 4];
    match evq_wait(queue, &mut events, WOKEN_TIMEOUT_NS) {
        Ok(1) => {
            if let Some(cookie) = WAIT_COOKIE.get(slot) {
                cookie.store(events.first().map_or(0, |event| event.cookie), Ordering::Release);
            }
            if let Some(bits) = WAIT_EVENTS.get(slot) {
                bits.store(events.first().map_or(0, |event| event.events), Ordering::Release);
            }
            status.store(1, Ordering::Release);
        }
        Ok(0) => status.store(2, Ordering::Release),
        _ => status.store(3, Ordering::Release),
    }
}

/// Spawn two blocked waiters, transition the source, and require both to wake.
fn wake_two(queue_a: &EventQueue, queue_b: &EventQueue, write_end: Handle) -> Result<(), &'static str> {
    for slot in 0..2 {
        WAIT_STATUS[slot].store(0, Ordering::Release);
        WAIT_COOKIE[slot].store(0, Ordering::Release);
        WAIT_EVENTS[slot].store(0, Ordering::Release);
    }
    WAIT_QUEUE[0].store(queue_a.handle().0, Ordering::Release);
    WAIT_QUEUE[1].store(queue_b.handle().0, Ordering::Release);
    let first = thread::spawn(waiter, 0, STACK_SIZE).map_err(|_| "waiter a spawn")?;
    let second = thread::spawn(waiter, 1, STACK_SIZE).map_err(|_| "waiter b spawn")?;
    nanosleep(SETTLE_NS).map_err(|_| "settle")?;
    if write(write_end, b"x") != Ok(1) {
        return Err("source write");
    }
    first.join().map_err(|_| "waiter a join")?;
    second.join().map_err(|_| "waiter b join")?;
    if WAIT_STATUS[0].load(Ordering::Acquire) != 1 || WAIT_STATUS[1].load(Ordering::Acquire) != 1 {
        return Err("a blocked waiter was not woken");
    }
    if WAIT_COOKIE[0].load(Ordering::Acquire) != COOKIE_A
        || WAIT_COOKIE[1].load(Ordering::Acquire) != COOKIE_B
    {
        return Err("waiter received the wrong registration");
    }
    if WAIT_EVENTS[0].load(Ordering::Acquire) & READABLE == 0
        || WAIT_EVENTS[1].load(Ordering::Acquire) & READABLE == 0
    {
        return Err("waiter reported no readiness");
    }
    Ok(())
}

/// R01/R02: two queues on one source, then queue-local delete.
fn two_queue() -> Result<(), &'static str> {
    let (read_end, write_end) = pipe().map_err(|_| "pipe")?;
    let queue_a = EventQueue::create().map_err(|_| "queue a")?;
    let queue_b = EventQueue::create().map_err(|_| "queue b")?;
    queue_a
        .add(read_end, READABLE, COOKIE_A)
        .map_err(|_| "add a")?;
    queue_b
        .add(read_end, READABLE, COOKIE_B)
        .map_err(|_| "add b")?;
    wake_two(&queue_a, &queue_b, write_end)?;
    // Drain the level, then prove the earlier delivery did not alias or remove either
    // registration: both queues must still wake on the next transition.
    let mut byte = [0u8; 1];
    if read(read_end, &mut byte) != Ok(1) {
        return Err("drain");
    }
    wake_two(&queue_a, &queue_b, write_end)?;
    // Queue-local delete: A's registration goes, B's stays.
    queue_a.delete(read_end).map_err(|_| "delete a")?;
    if write(write_end, b"z") != Ok(1) {
        return Err("source write after delete");
    }
    let mut events = [EvqEvent::default(); 4];
    if evq_wait(queue_b.handle(), &mut events, WOKEN_TIMEOUT_NS).map_err(|_| "wait b")? != 1
        || events.first().map_or(0, |event| event.cookie) != COOKIE_B
    {
        return Err("delete removed the other queue's registration");
    }
    if evq_wait(queue_a.handle(), &mut events, IDLE_TIMEOUT_NS).map_err(|_| "wait a")? != 0 {
        return Err("deleted queue still delivered");
    }
    println!("s893: two-queue ok");
    Ok(())
}

/// R04: only the two registrations of the signalled source are examined.
fn per_source() -> Result<(), &'static str> {
    let (read_end, write_end) = pipe().map_err(|_| "shared pipe")?;
    let shared_a = EventQueue::create().map_err(|_| "shared a")?;
    let shared_b = EventQueue::create().map_err(|_| "shared b")?;
    shared_a
        .add(read_end, READABLE, COOKIE_A)
        .map_err(|_| "shared add a")?;
    shared_b
        .add(read_end, READABLE, COOKIE_B)
        .map_err(|_| "shared add b")?;
    let mut unrelated = 0usize;
    while unrelated < UNRELATED {
        let queue = EventQueue::create().map_err(|_| "unrelated queue")?;
        let event = raven_rt::event::event_create().map_err(|_| "unrelated event")?;
        queue
            .add(event, SIGNALED, unrelated as u64)
            .map_err(|_| "unrelated add")?;
        unrelated = unrelated.saturating_add(1);
    }
    wake_two(&shared_a, &shared_b, write_end)?;
    // Drop both registrations before exit so the teardown release does not add a second visit of
    // the same two registrations: the counter then isolates the one signal transition.
    shared_a.delete(read_end).map_err(|_| "shared delete a")?;
    shared_b.delete(read_end).map_err(|_| "shared delete b")?;
    println!("s893: per-source ok");
    Ok(())
}

/// R05: an idle timer is not revisited; expiry and cancel touch only their registrations.
fn timer_deadline() -> Result<(), &'static str> {
    let observed_queue = EventQueue::create().map_err(|_| "timer queue")?;
    let observed = create_timer().map_err(|_| "observed timer")?;
    observed_queue
        .add(observed, SIGNALED, COOKIE_A)
        .map_err(|_| "observed add")?;
    timer_set(observed, TIMER_NS, 0).map_err(|_| "observed set")?;

    let cancelled_queue = EventQueue::create().map_err(|_| "cancelled queue")?;
    let cancelled = create_timer().map_err(|_| "cancelled timer")?;
    timer_set(cancelled, TIMER_NS, 0).map_err(|_| "cancelled set")?;
    cancelled_queue
        .add(cancelled, SIGNALED, COOKIE_B)
        .map_err(|_| "cancelled add")?;
    cancelled_queue
        .delete(cancelled)
        .map_err(|_| "cancelled delete")?;

    let mut idle = 0usize;
    while idle < IDLE_TIMERS {
        let queue = EventQueue::create().map_err(|_| "idle queue")?;
        let timer = create_timer().map_err(|_| "idle timer")?;
        timer_set(timer, IDLE_TIMER_NS, 0).map_err(|_| "idle set")?;
        queue
            .add(timer, SIGNALED, idle as u64)
            .map_err(|_| "idle add")?;
        idle = idle.saturating_add(1);
    }

    // No timer is due yet: the tick must not visit any registration.
    nanosleep(100_000_000).map_err(|_| "idle sleep")?;
    let mut events = [EvqEvent::default(); 4];
    if evq_wait(observed_queue.handle(), &mut events, TIMER_WAIT_NS).map_err(|_| "timer wait")?
        != 1
        || events.first().map_or(0, |event| event.events) & SIGNALED == 0
    {
        return Err("observed timer did not expire");
    }
    println!("s893: timer ok");
    Ok(())
}

/// R02: handle close removes every registration for that handle.
fn close_all() -> Result<(), &'static str> {
    let (read_end, _write_end) = pipe().map_err(|_| "close pipe")?;
    let queue_a = EventQueue::create().map_err(|_| "close a")?;
    let queue_b = EventQueue::create().map_err(|_| "close b")?;
    queue_a
        .add(read_end, READABLE, COOKIE_A)
        .map_err(|_| "close add a")?;
    queue_b
        .add(read_end, READABLE, COOKIE_B)
        .map_err(|_| "close add b")?;
    handle_close(read_end).map_err(|_| "close source")?;
    if queue_a.delete(read_end) != Err(Errno::ENOENT) {
        return Err("queue a kept the closed registration");
    }
    if queue_b.delete(read_end) != Err(Errno::ENOENT) {
        return Err("queue b kept the closed registration");
    }
    // A fresh pipe (the slot may be reused) must not inherit either registration.
    let (fresh_read, fresh_write) = pipe().map_err(|_| "fresh pipe")?;
    if write(fresh_write, b"q") != Ok(1) {
        return Err("fresh write");
    }
    let mut events = [EvqEvent::default(); 4];
    if evq_wait(queue_a.handle(), &mut events, IDLE_TIMEOUT_NS).map_err(|_| "fresh wait a")? != 0 {
        return Err("queue a inherited the reused handle");
    }
    if evq_wait(queue_b.handle(), &mut events, IDLE_TIMEOUT_NS).map_err(|_| "fresh wait b")? != 0 {
        return Err("queue b inherited the reused handle");
    }
    let mut byte = [0u8; 1];
    if read(fresh_read, &mut byte) != Ok(1) {
        return Err("fresh drain");
    }
    println!("s893: close ok");
    Ok(())
}

/// R02 process-exit half: leave two registrations for the exit hook to remove.
fn exit_cleanup() -> Result<(), &'static str> {
    let (read_end, _write_end) = pipe().map_err(|_| "exit pipe")?;
    let queue_a = EventQueue::create().map_err(|_| "exit a")?;
    let queue_b = EventQueue::create().map_err(|_| "exit b")?;
    queue_a
        .add(read_end, READABLE, COOKIE_A)
        .map_err(|_| "exit add a")?;
    queue_b
        .add(read_end, READABLE, COOKIE_B)
        .map_err(|_| "exit add b")?;
    println!("s893: exit-cleanup ready");
    Ok(())
}

/// Writer half of the ready-before-sleep handshake.
fn ready_writer(_: usize) {
    let data = Handle(READY_WRITE.load(Ordering::Acquire));
    let ack = Handle(READY_ACK_READ.load(Ordering::Acquire));
    let mut byte = [0u8; 1];
    let mut round = 0usize;
    while round < ROUNDS {
        if write(data, b"x") != Ok(1) {
            return;
        }
        if read(ack, &mut byte) != Ok(1) {
            return;
        }
        round = round.saturating_add(1);
    }
    READY_WRITER_DONE.store(true, Ordering::Release);
}

/// R03: every transition between the readiness snapshot and sleep is delivered.
fn ready_before_sleep() -> Result<(), &'static str> {
    let (data_read, data_write) = pipe().map_err(|_| "ready data pipe")?;
    let (ack_read, ack_write) = pipe().map_err(|_| "ready ack pipe")?;
    let queue = EventQueue::create().map_err(|_| "ready queue")?;
    queue
        .add(data_read, READABLE, COOKIE_A)
        .map_err(|_| "ready add")?;
    READY_WRITE.store(data_write.0, Ordering::Release);
    READY_ACK_READ.store(ack_read.0, Ordering::Release);
    let writer = thread::spawn(ready_writer, 0, STACK_SIZE).map_err(|_| "writer spawn")?;
    let mut events = [EvqEvent::default(); 4];
    let mut byte = [0u8; 1];
    let mut round = 0usize;
    while round < ROUNDS {
        if evq_wait(queue.handle(), &mut events, WOKEN_TIMEOUT_NS).map_err(|_| "ready wait")? != 1 {
            return Err("lost wake between snapshot and sleep");
        }
        if read(data_read, &mut byte) != Ok(1) {
            return Err("ready data read");
        }
        if write(ack_write, b"a") != Ok(1) {
            return Err("ready ack write");
        }
        round = round.saturating_add(1);
    }
    writer.join().map_err(|_| "writer join")?;
    if !READY_WRITER_DONE.load(Ordering::Acquire) {
        return Err("writer did not finish");
    }
    println!("s893: ready ok");
    Ok(())
}

fn child_role(role: &str) -> i32 {
    let result = match role {
        "two-queue" => two_queue(),
        "per-source" => per_source(),
        "timer" => timer_deadline(),
        "close" => close_all(),
        "exit" => exit_cleanup(),
        "ready" => ready_before_sleep(),
        _ => return 2,
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            println!("s893: failed {message}");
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
    let roles = ["two-queue", "per-source", "timer", "close", "exit", "ready"];
    for role in roles {
        let child = match spawn_role(&initfs, role) {
            Ok(child) => child,
            Err(error) => {
                println!("s893: failed role spawn {role} {:?}", error);
                raven_rt::sys::exit(1)
            }
        };
        if proc_wait(child).unwrap_or(-1) != 0 {
            fail("role wait");
        }
        let _ = handle_close(child);
    }
    println!("s893: ok");
    0
}
