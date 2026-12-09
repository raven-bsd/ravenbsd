// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S916 event ready-list fixture.
//!
//! R01: one wait over a queue with 512 unrelated registrations must probe only the one
//! membership that a source transition activated (the kernel prints `s916: wait` counters).
//! R02: an unwatched close must not sweep the watcher indexes or visit queue state; a watched
//! close is classified once and detaches only its two queues (`s916: close` counters).
//! R03: ready delivery, a copyout fault in the second record, queue-local delete, one source in
//! two queues and the close hook all run in one guest image, beside the S893 rows.
//!
//! Roles are selected by `argv[1]`; the parent spawns every role and waits for it.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls and unmapped buffers; every block documents its contract.

use core::mem::size_of;

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::Handle;
use raven_initfs::Initfs;
use raven_rt::entry;
use raven_rt::event::{
    EventQueue, EvqEvent, READABLE, SIGNALED, event_create, event_signal,
};
use raven_rt::pipe::pipe;
use raven_rt::println;
use raven_rt::spawn::{SpawnError, SpawnOptions, spawn};
use raven_rt::sys::{handle_close, map_anonymous, map_initfs, read, syscall6, unmap, write};

entry!(main);

/// First queue cookie.
const COOKIE_A: u64 = 0x9160_0001;
/// Second queue cookie.
const COOKIE_B: u64 = 0x9160_0002;
/// Cookie of the activation that the measured wait must deliver.
const READY_COOKIE: u64 = 0x9160_0100;
/// Unrelated registrations in the ready-list and close scenarios.
const UNRELATED: usize = 512;
/// A wait that must not deliver gets this long.
const IDLE_TIMEOUT_NS: u64 = 20_000_000;
/// A wait that must deliver gets this long.
const WOKEN_TIMEOUT_NS: u64 = 500_000_000;
/// Page size for the partial-copyout window.
const PAGE: usize = 4096;

fn fail(message: &str) -> ! {
    println!("s916: failed {message}");
    raven_rt::sys::exit(1)
}

fn checked(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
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

/// R01: 512 unrelated registrations, one activated doorbell, one bounded wait.
fn ready_list() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "ready queue")?;
    let mut unrelated = 0usize;
    while unrelated < UNRELATED {
        let source = event_create().map_err(|_| "unrelated event")?;
        queue
            .add(source, SIGNALED, unrelated as u64)
            .map_err(|_| "unrelated add")?;
        unrelated = unrelated.saturating_add(1);
    }
    let bell = event_create().map_err(|_| "ready event")?;
    queue
        .add(bell, SIGNALED, READY_COOKIE)
        .map_err(|_| "ready add")?;
    event_signal(bell, 0).map_err(|_| "ready signal")?;
    let mut events = [EvqEvent::default(); 1];
    if queue
        .wait(&mut events, WOKEN_TIMEOUT_NS)
        .map_err(|_| "ready wait")?
        != 1
    {
        return Err("ready wait did not deliver one record");
    }
    let (cookie, bits) = fields(events[0]);
    if cookie != READY_COOKIE || bits & SIGNALED == 0 {
        return Err("ready wait delivered the wrong record");
    }
    println!("s916: ready ok");
    Ok(())
}

/// R03: the second record lands in an unmapped page; the first record is still delivered.
fn partial_copy() -> Result<(), &'static str> {
    let (first_read, first_write) = pipe().map_err(|_| "partial pipe a")?;
    let (second_read, second_write) = pipe().map_err(|_| "partial pipe b")?;
    let queue = EventQueue::create().map_err(|_| "partial queue")?;
    queue
        .add(first_read, READABLE, COOKIE_A)
        .map_err(|_| "partial add a")?;
    queue
        .add(second_read, READABLE, COOKIE_B)
        .map_err(|_| "partial add b")?;
    if write(first_write, b"a") != Ok(1) || write(second_write, b"b") != Ok(1) {
        return Err("partial source write");
    }
    let base = map_anonymous(2 * PAGE).map_err(|_| "partial map")?;
    unmap(Handle::SELF_PROC, base.saturating_add(PAGE), PAGE).map_err(|_| "partial unmap")?;
    let address = base.saturating_add(PAGE).saturating_sub(size_of::<EvqEvent>());
    if evq_wait_raw(queue.handle(), address, 2, WOKEN_TIMEOUT_NS) != Err(Errno::EFAULT) {
        return Err("partial copyout did not fault");
    }
    // SAFETY: `address` is the last record of the mapped first page.
    let first = unsafe { *(address as *const EvqEvent) };
    if fields(first) != (COOKIE_A, READABLE) {
        return Err("partial copyout lost the first record");
    }
    // Both level registrations remain queued; a bounded wait sees both.
    let mut events = [EvqEvent::default(); 2];
    if queue
        .wait(&mut events, WOKEN_TIMEOUT_NS)
        .map_err(|_| "partial drain")?
        != 2
    {
        return Err("partial drain did not deliver both records");
    }
    let mut seen_a = false;
    let mut seen_b = false;
    for event in events {
        match fields(event) {
            (COOKIE_A, READABLE) => seen_a = true,
            (COOKIE_B, READABLE) => seen_b = true,
            _ => return Err("partial drain delivered the wrong record"),
        }
    }
    if !seen_a || !seen_b {
        return Err("partial drain missed a registration");
    }
    println!("s916: partial ok");
    Ok(())
}

/// R03: one source in two queues, queue-local delete, then close removes both.
fn multi_queue() -> Result<(), &'static str> {
    let (read_end, write_end) = pipe().map_err(|_| "multiq pipe")?;
    let queue_a = EventQueue::create().map_err(|_| "multiq a")?;
    let queue_b = EventQueue::create().map_err(|_| "multiq b")?;
    queue_a
        .add(read_end, READABLE, COOKIE_A)
        .map_err(|_| "multiq add a")?;
    queue_b
        .add(read_end, READABLE, COOKIE_B)
        .map_err(|_| "multiq add b")?;
    if write(write_end, b"x") != Ok(1) {
        return Err("multiq write a");
    }
    let mut events = [EvqEvent::default(); 1];
    if queue_a
        .wait(&mut events, WOKEN_TIMEOUT_NS)
        .map_err(|_| "multiq wait a")?
        != 1
        || fields(events[0]) != (COOKIE_A, READABLE)
    {
        return Err("multiq queue a did not deliver");
    }
    if queue_b
        .wait(&mut events, WOKEN_TIMEOUT_NS)
        .map_err(|_| "multiq wait b")?
        != 1
        || fields(events[0]) != (COOKIE_B, READABLE)
    {
        return Err("multiq queue b did not deliver");
    }
    let mut byte = [0u8; 1];
    if read(read_end, &mut byte) != Ok(1) {
        return Err("multiq drain");
    }
    queue_a.delete(read_end).map_err(|_| "multiq delete a")?;
    if write(write_end, b"y") != Ok(1) {
        return Err("multiq write b");
    }
    if queue_b
        .wait(&mut events, WOKEN_TIMEOUT_NS)
        .map_err(|_| "multiq wait b2")?
        != 1
        || fields(events[0]) != (COOKIE_B, READABLE)
    {
        return Err("queue-local delete removed the other registration");
    }
    if queue_a
        .wait(&mut events, IDLE_TIMEOUT_NS)
        .map_err(|_| "multiq idle a")?
        != 0
    {
        return Err("deleted queue still delivered");
    }
    if read(read_end, &mut byte) != Ok(1) {
        return Err("multiq final drain");
    }
    handle_close(read_end).map_err(|_| "multiq close")?;
    if queue_a.delete(read_end) != Err(Errno::ENOENT) {
        return Err("multiq queue a kept the closed registration");
    }
    if queue_b.delete(read_end) != Err(Errno::ENOENT) {
        return Err("multiq queue b kept the closed registration");
    }
    println!("s916: multiq ok");
    Ok(())
}

/// R02: an unwatched close with 512 live watchers must not sweep or visit queue state.
fn close_unwatched() -> Result<(), &'static str> {
    let queue = EventQueue::create().map_err(|_| "close queue")?;
    let mut unrelated = 0usize;
    while unrelated < UNRELATED {
        let source = event_create().map_err(|_| "close source")?;
        queue
            .add(source, SIGNALED, unrelated as u64)
            .map_err(|_| "close add")?;
        unrelated = unrelated.saturating_add(1);
    }
    let unwatched = event_create().map_err(|_| "unwatched handle")?;
    handle_close(unwatched).map_err(|_| "unwatched close")?;
    println!("s916: close-unwatched ok");
    Ok(())
}

/// R02: a watched handle is classified once and detaches both queues that joined it.
fn close_watched() -> Result<(), &'static str> {
    let (read_end, _write_end) = pipe().map_err(|_| "watched pipe")?;
    let queue_a = EventQueue::create().map_err(|_| "watched a")?;
    let queue_b = EventQueue::create().map_err(|_| "watched b")?;
    queue_a
        .add(read_end, READABLE, COOKIE_A)
        .map_err(|_| "watched add a")?;
    queue_b
        .add(read_end, READABLE, COOKIE_B)
        .map_err(|_| "watched add b")?;
    handle_close(read_end).map_err(|_| "watched close")?;
    if queue_a.delete(read_end) != Err(Errno::ENOENT) {
        return Err("watched queue a kept the closed registration");
    }
    if queue_b.delete(read_end) != Err(Errno::ENOENT) {
        return Err("watched queue b kept the closed registration");
    }
    println!("s916: close-watched ok");
    Ok(())
}

fn child_role(role: &str) -> i32 {
    let result = match role {
        "ready" => ready_list(),
        "partial" => partial_copy(),
        "multiq" => multi_queue(),
        "close-unwatched" => close_unwatched(),
        "close-watched" => close_watched(),
        _ => return 2,
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            println!("s916: failed {message}");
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
        syscall6(
            Syscall::PROC_WAIT as usize,
            process.0 as usize,
            &mut code as *mut i32 as usize,
            0,
            0,
            0,
            0,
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
    let roles = [
        "ready",
        "partial",
        "multiq",
        "close-unwatched",
        "close-watched",
    ];
    for role in roles {
        let child = match spawn_role(&initfs, role) {
            Ok(child) => child,
            Err(error) => {
                println!("s916: failed role spawn {role} {:?}", error);
                raven_rt::sys::exit(1)
            }
        };
        if proc_wait(child).unwrap_or(-1) != 0 {
            fail("role wait");
        }
        let _ = handle_close(child);
    }
    println!("s916: ok");
    0
}
