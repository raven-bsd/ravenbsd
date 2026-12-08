// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S882 duplex garbage-collection fixture.
//!
//! R01 builds an unreachable two-endpoint handle cycle through the production `duplex_sendmsg`
//! path and observes the ownership counters without ever calling `DUPLEX_COLLECT`; the automatic
//! collector must reclaim it. R02 keeps one external reference on a cyclic pair and verifies that
//! every reachable queue survives a collection and still delivers its handle and data, in both
//! stream and datagram mode. R03 runs concurrent send/receive/close on a reachable pair while a
//! root-driven collection loop runs; every sent byte and control handle must arrive in order.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, clock};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{clock_get, handle_close, nanosleep, syscall6, yield_now};
use raven_rt::thread;

entry!(main);

/// Raw `duplex_pair(out: *mut [u32; 2], flags: u32) -> 0`.
const DUPLEX_PAIR: usize = 0x110;
/// Raw `duplex_sendmsg(handle: u32, msg: *mut DuplexMessage) -> bytes`.
const DUPLEX_SENDMSG: usize = 0x112;
/// Raw `duplex_recvmsg(handle: u32, msg: *mut DuplexMessage) -> bytes`.
const DUPLEX_RECVMSG: usize = 0x113;
/// Diagnostic flag for `duplex_pair`: write [`Stats`] instead of creating a pair.
const DUPLEX_DIAGNOSTIC: u32 = 0x8000_0000;
/// Diagnostic flag for `duplex_pair`: run one collection pass, then write [`Stats`].
const DUPLEX_COLLECT: u32 = 0x4000_0000;
/// Datagram pair mode.
const DUPLEX_DATAGRAM: u32 = 1;
/// Native non-blocking descriptor flag.
const O_NONBLOCK: u32 = 0o4000;
/// `SOL_SOCKET` control level.
const SOL_SOCKET: u32 = 1;
/// `SCM_RIGHTS` control type.
const SCM_RIGHTS: u32 = 1;
/// Bytes in one control record that carries one handle.
const CONTROL_BYTES: u32 = 20;
/// Maximum time to wait for the automatic collector to reclaim a cycle.
const AUTO_TIMEOUT_MS: u64 = 6000;
/// Maximum time a reachable receive may wait for its queued data.
const REACHABLE_TIMEOUT_MS: u64 = 3000;
/// Declared budget for one collection pass in the concurrency row.
const MAX_PASS_US: u64 = 50_000;
/// Declared budget for one concurrent send or receive syscall.
const MAX_OP_US: u64 = 50_000;
/// Worker stack size.
const STACK_SIZE: usize = 64 * 1024;
/// Concurrent send/receive rounds.
const THREAD_ROUNDS: u32 = 512;

/// Ownership counters written by the `DUPLEX_DIAGNOSTIC` query.
#[repr(C)]
struct Stats {
    pairs: u64,
    ends: u64,
    pending: u64,
    controls: u64,
}

/// User-visible duplex message header.
#[repr(C)]
struct Message {
    data: u64,
    data_len: u64,
    control: u64,
    control_len: u64,
    flags: u32,
    handle_count: u32,
}

/// One control record header followed by one handle id.
#[repr(C)]
struct ControlRecord {
    len: u32,
    level: u32,
    kind: u32,
    count: u32,
    handle: u32,
}

static SEND_ENDPOINT: AtomicU32 = AtomicU32::new(0);
static RECV_ENDPOINT: AtomicU32 = AtomicU32::new(0);
static SENT: AtomicU32 = AtomicU32::new(0);
static RECEIVED: AtomicU32 = AtomicU32::new(0);
static MAX_OP_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SENDER_DONE: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static FAILED: AtomicBool = AtomicBool::new(false);

fn sys6(number: usize, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize, a5: usize) -> isize {
    // SAFETY: scalar syscall arguments; the kernel validates every pointer and value.
    unsafe { syscall6(number, a0, a1, a2, a3, a4, a5) }
}

fn now_ns() -> u64 {
    let time = match clock_get(clock::MONOTONIC) {
        Ok(time) => time,
        Err(_) => return 0,
    };
    u64::try_from(time.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(time.tv_nsec).unwrap_or(0))
}

fn now_ms() -> u64 {
    now_ns() / 1_000_000
}

fn pair(flags: u32) -> Result<(Handle, Handle), Errno> {
    let mut handles = [0u32; 2];
    let result = sys6(
        DUPLEX_PAIR,
        handles.as_mut_ptr() as usize,
        flags as usize,
        0,
        0,
        0,
        0,
    );
    Errno::from_ret(result)?;
    Ok((Handle(handles[0]), Handle(handles[1])))
}

fn stats() -> Result<Stats, Errno> {
    let mut stats = Stats {
        pairs: 0,
        ends: 0,
        pending: 0,
        controls: 0,
    };
    let result = sys6(
        DUPLEX_PAIR,
        (&mut stats as *mut Stats) as usize,
        DUPLEX_DIAGNOSTIC as usize,
        0,
        0,
        0,
        0,
    );
    Errno::from_ret(result)?;
    Ok(stats)
}

fn collect() -> Result<Stats, Errno> {
    let mut stats = Stats {
        pairs: 0,
        ends: 0,
        pending: 0,
        controls: 0,
    };
    let result = sys6(
        DUPLEX_PAIR,
        (&mut stats as *mut Stats) as usize,
        (DUPLEX_DIAGNOSTIC | DUPLEX_COLLECT) as usize,
        0,
        0,
        0,
        0,
    );
    Errno::from_ret(result)?;
    Ok(stats)
}

fn send_handle(endpoint: Handle, handle: Handle, byte: u8) -> Result<usize, Errno> {
    let mut data = byte;
    let mut record = ControlRecord {
        len: CONTROL_BYTES,
        level: SOL_SOCKET,
        kind: SCM_RIGHTS,
        count: 1,
        handle: handle.0,
    };
    let mut message = Message {
        data: (&mut data as *mut u8) as u64,
        data_len: 1,
        control: (&mut record as *mut ControlRecord) as u64,
        control_len: u64::from(CONTROL_BYTES),
        flags: 0,
        handle_count: 0,
    };
    let result = sys6(
        DUPLEX_SENDMSG,
        endpoint.0 as usize,
        (&mut message as *mut Message) as usize,
        0,
        0,
        0,
        0,
    );
    Errno::from_ret(result)
}

/// Receive one byte and one `SCM_RIGHTS` handle.
fn recv_handle(endpoint: Handle) -> Result<(u8, Handle), Errno> {
    let mut data = 0u8;
    let mut record = ControlRecord {
        len: 0,
        level: 0,
        kind: 0,
        count: 0,
        handle: 0,
    };
    let mut message = Message {
        data: (&mut data as *mut u8) as u64,
        data_len: 1,
        control: (&mut record as *mut ControlRecord) as u64,
        control_len: u64::from(CONTROL_BYTES),
        flags: 0,
        handle_count: 0,
    };
    let result = sys6(
        DUPLEX_RECVMSG,
        endpoint.0 as usize,
        (&mut message as *mut Message) as usize,
        0,
        0,
        0,
        0,
    );
    Errno::from_ret(result)?;
    if result != 1 || message.handle_count != 1 {
        return Err(Errno::EINVAL);
    }
    if record.len != CONTROL_BYTES
        || record.level != SOL_SOCKET
        || record.kind != SCM_RIGHTS
        || record.count != 1
    {
        return Err(Errno::EINVAL);
    }
    Ok((data, Handle(record.handle)))
}

/// Receive with a bounded retry on `EAGAIN`; the pair is non-blocking so a lost queue fails
/// the row instead of hanging the guest.
fn recv_deadline(endpoint: Handle, timeout_ms: u64) -> Result<(u8, Handle), Errno> {
    let deadline = now_ms().saturating_add(timeout_ms);
    loop {
        match recv_handle(endpoint) {
            Err(Errno::EAGAIN) => {
                if now_ms() >= deadline {
                    return Err(Errno::ETIMEDOUT);
                }
                let _ = nanosleep(1_000_000);
            }
            other => return other,
        }
    }
}

/// R01: close every external reference to a cyclic pair and wait for the automatic collector.
fn unreachable_cycle_is_reclaimed() -> Result<bool, Errno> {
    let baseline = stats()?;
    let (left, right) = pair(O_NONBLOCK)?;
    send_handle(left, left, b'L')?;
    send_handle(right, right, b'R')?;
    handle_close(left)?;
    handle_close(right)?;
    let deadline = now_ms().saturating_add(AUTO_TIMEOUT_MS);
    loop {
        let current = stats()?;
        if current.pairs <= baseline.pairs && current.pending <= baseline.pending {
            println!(
                "s882: auto=1 pairs={} pending={}",
                current.pairs.saturating_sub(baseline.pairs),
                current.pending.saturating_sub(baseline.pending),
            );
            return Ok(true);
        }
        if now_ms() >= deadline {
            println!(
                "s882: auto=0 pairs={} pending={}",
                current.pairs.saturating_sub(baseline.pairs),
                current.pending.saturating_sub(baseline.pending),
            );
            return Ok(false);
        }
        let _ = nanosleep(10_000_000);
    }
}

/// R02: one externally referenced endpoint keeps the whole cyclic pair, its queued handles and
/// the data attached to them; a forced collection must not clear any of it.
fn reachable_cycle_is_preserved(flags: u32) -> Result<bool, Errno> {
    let baseline = stats()?;
    let (left, right) = pair(flags | O_NONBLOCK)?;
    send_handle(left, left, b'A')?;
    send_handle(right, right, b'B')?;
    handle_close(right)?;
    // Force one collection as the diagnostic root trigger and let the automatic pass observe the
    // same graph; both must preserve the reachable queues.
    let _ = collect()?;
    let _ = nanosleep(1_200_000_000);
    let (byte, received_right) = recv_deadline(left, REACHABLE_TIMEOUT_MS)?;
    let (byte_back, received_left) = recv_deadline(received_right, REACHABLE_TIMEOUT_MS)?;
    handle_close(received_left)?;
    handle_close(received_right)?;
    handle_close(left)?;
    let deadline = now_ms().saturating_add(AUTO_TIMEOUT_MS);
    while stats()?.pairs > baseline.pairs || stats()?.pending > baseline.pending {
        if now_ms() >= deadline {
            return Ok(false);
        }
        let _ = nanosleep(10_000_000);
    }
    Ok(byte == b'B' && byte_back == b'A')
}

fn sender(_arg: usize) {
    let endpoint = Handle(SEND_ENDPOINT.load(Ordering::Acquire));
    let handle = Handle(RECV_ENDPOINT.load(Ordering::Acquire));
    for index in 0..THREAD_ROUNDS {
        if STOP.load(Ordering::Acquire) || FAILED.load(Ordering::Acquire) {
            break;
        }
        let byte = (index & 0xff) as u8;
        let mut sent = false;
        while !sent {
            let started = now_ns();
            match send_handle(endpoint, handle, byte) {
                Ok(1) => {
                    sent = true;
                    let elapsed = now_ns().saturating_sub(started);
                    MAX_OP_NS.fetch_max(elapsed, Ordering::AcqRel);
                }
                Ok(_) => {
                    FAILED.store(true, Ordering::Release);
                    return;
                }
                Err(Errno::EAGAIN) => yield_now(),
                Err(_) => {
                    FAILED.store(true, Ordering::Release);
                    return;
                }
            }
        }
        SENT.store(index.saturating_add(1), Ordering::Release);
    }
    SENDER_DONE.store(true, Ordering::Release);
}

fn receiver(_arg: usize) {
    let endpoint = Handle(RECV_ENDPOINT.load(Ordering::Acquire));
    let deadline = now_ms().saturating_add(15_000);
    let mut expected = 0u32;
    while expected < THREAD_ROUNDS {
        if STOP.load(Ordering::Acquire) || FAILED.load(Ordering::Acquire) {
            break;
        }
        let started = now_ns();
        match recv_handle(endpoint) {
            Ok((byte, handle)) => {
                let elapsed = now_ns().saturating_sub(started);
                MAX_OP_NS.fetch_max(elapsed, Ordering::AcqRel);
                let _ = handle_close(handle);
                if byte != (expected & 0xff) as u8 {
                    FAILED.store(true, Ordering::Release);
                    break;
                }
                expected = expected.saturating_add(1);
            }
            Err(Errno::EAGAIN) => {
                if now_ms() >= deadline {
                    FAILED.store(true, Ordering::Release);
                    break;
                }
                yield_now();
            }
            Err(_) => {
                FAILED.store(true, Ordering::Release);
                break;
            }
        }
    }
    RECEIVED.store(expected, Ordering::Release);
}

/// R03: reachable data and control handles under concurrent send/receive/close and collection.
fn concurrent_mutation_keeps_reachable_data() -> Result<bool, Errno> {
    let baseline = stats()?;
    let (left, right) = pair(O_NONBLOCK)?;
    SEND_ENDPOINT.store(left.0, Ordering::Release);
    RECV_ENDPOINT.store(right.0, Ordering::Release);
    let send_worker = thread::spawn(sender, 0, STACK_SIZE)?;
    let recv_worker = thread::spawn(receiver, 0, STACK_SIZE)?;
    let deadline = now_ms().saturating_add(20_000);
    let mut passes = 0u32;
    let mut max_pass_us = 0u64;
    while !FAILED.load(Ordering::Acquire) {
        if SENDER_DONE.load(Ordering::Acquire) && RECEIVED.load(Ordering::Acquire) >= THREAD_ROUNDS
        {
            break;
        }
        if now_ms() >= deadline {
            FAILED.store(true, Ordering::Release);
            break;
        }
        let started = now_ns();
        let _ = collect()?;
        let elapsed = now_ns().saturating_sub(started) / 1_000;
        max_pass_us = max_pass_us.max(elapsed);
        passes = passes.saturating_add(1);
        yield_now();
    }
    STOP.store(true, Ordering::Release);
    let _ = send_worker.join();
    let _ = recv_worker.join();
    let sent = SENT.load(Ordering::Acquire);
    let received = RECEIVED.load(Ordering::Acquire);
    let failed = FAILED.load(Ordering::Acquire);
    let max_op_us = MAX_OP_NS.load(Ordering::Acquire) / 1_000;
    handle_close(left)?;
    handle_close(right)?;
    let clean = sent == THREAD_ROUNDS
        && received == THREAD_ROUNDS
        && !failed
        && max_pass_us <= MAX_PASS_US
        && max_op_us <= MAX_OP_US;
    println!(
        "s882: concurrent sent={} received={} failed={} passes={} max_pass_us={} max_op_us={}",
        sent,
        received,
        u8::from(failed),
        passes,
        max_pass_us,
        max_op_us,
    );
    let deadline = now_ms().saturating_add(AUTO_TIMEOUT_MS);
    while stats()?.pairs > baseline.pairs || stats()?.pending > baseline.pending {
        if now_ms() >= deadline {
            return Ok(false);
        }
        let _ = nanosleep(10_000_000);
    }
    Ok(clean)
}

fn run() -> Result<bool, Errno> {
    let automatic = unreachable_cycle_is_reclaimed()?;
    let stream = reachable_cycle_is_preserved(0)?;
    let datagram = reachable_cycle_is_preserved(DUPLEX_DATAGRAM)?;
    println!(
        "s882: reachable stream={} datagram={}",
        u8::from(stream),
        u8::from(datagram),
    );
    let concurrent = concurrent_mutation_keeps_reachable_data()?;
    Ok(automatic && stream && datagram && concurrent)
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(true) => {
            println!("s882: ok");
            0
        }
        Ok(false) => {
            println!("s882: fail");
            1
        }
        Err(error) => {
            println!("s882: error {error:?}");
            1
        }
    }
}
