// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S910 duplex data-plane and rights-collection fixture.
//!
//! The rows separate the ordinary stream data path from the rights collector:
//!
//! R01/R04: while the root triggers a diagnostic collection over a large reachable control graph,
//! a writer on an independent pair keeps sending plain bytes. A per-socket data path completes
//! many sends during the pass; a global collection lock in the plain path blocks the writer for
//! the whole pass. The row also records the maximum plain-send latency and the pass duration.
//!
//! R03: with no rights in flight after a 2.5 s idle window, the kernel prints its collector wake
//! deltas (`idle=0 passes=0 pending=0`). A real `SCM_RIGHTS` send must wake the collector once
//! (`passes>=1 pending=1`).
//!
//! R02: an `SCM_RIGHTS` transfer installs a working duplicate handle, the final close makes the
//! peer read EOF, and the ownership counters return to baseline. The large graph teardown also
//! proves collection progress.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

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
/// Native non-blocking descriptor flag.
const O_NONBLOCK: u32 = 0o4000;
/// `SOL_SOCKET` control level.
const SOL_SOCKET: u32 = 1;
/// `SCM_RIGHTS` control type.
const SCM_RIGHTS: u32 = 1;
/// Bytes in one control record that carries one handle.
const CONTROL_BYTES: u32 = 20;

/// Pair count in the measured reachable graph.
const PLAIN_PAIRS: usize = 256;
/// Control records per pair in the measured reachable graph.
const PLAIN_RECORDS: usize = 32;
/// A meaningful collection pass must take at least this long.
const MIN_COLLECT_US: u64 = 1_000;
/// A plain send path without the collection lock must complete at least this many sends during
/// one reachable-graph collection pass.
const MIN_SENDS_DURING_PASS: u64 = 20;
/// Idle window with no rights in flight.
const IDLE_NS: u64 = 2_500_000_000;
/// Wait for a rights event to wake the collector and for the donor one-second tick.
const RIGHTS_WAKE_NS: u64 = 2_000_000_000;
/// Maximum wait for ownership counters to return to baseline.
const BASELINE_TIMEOUT_MS: u64 = 10_000;
/// Maximum wait for one queued receive.
const RECV_TIMEOUT_MS: u64 = 3_000;
/// Worker stack size.
const STACK_SIZE: usize = 64 * 1024;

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

static WRITE_ENDPOINT: AtomicU32 = AtomicU32::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static PLAIN_FAILED: AtomicBool = AtomicBool::new(false);
static WRITE_COUNT: AtomicU64 = AtomicU64::new(0);
static MAX_WRITE_NS: AtomicU64 = AtomicU64::new(0);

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

/// Run one root diagnostics collection. When `s910-duplex-gc=1` is on the kernel command line,
/// the kernel prints the collector wake/pass deltas and the in-flight rights count.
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

fn send_message(
    endpoint: Handle,
    data: &mut [u8],
    control: &mut [u8],
    control_len: u32,
) -> Result<usize, Errno> {
    let mut message = Message {
        data: data.as_mut_ptr() as u64,
        data_len: data.len() as u64,
        control: control.as_mut_ptr() as u64,
        control_len: u64::from(control_len),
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

fn send_byte(endpoint: Handle, byte: u8) -> Result<usize, Errno> {
    let mut data = [byte];
    send_message(endpoint, &mut data, &mut [], 0)
}

fn send_handle(endpoint: Handle, handle: Handle, byte: u8) -> Result<usize, Errno> {
    let mut data = [byte];
    let mut bytes = [0u8; CONTROL_BYTES as usize];
    bytes[0..4].copy_from_slice(&CONTROL_BYTES.to_ne_bytes());
    bytes[4..8].copy_from_slice(&SOL_SOCKET.to_ne_bytes());
    bytes[8..12].copy_from_slice(&SCM_RIGHTS.to_ne_bytes());
    bytes[12..16].copy_from_slice(&1u32.to_ne_bytes());
    bytes[16..20].copy_from_slice(&handle.0.to_ne_bytes());
    send_message(endpoint, &mut data, &mut bytes, CONTROL_BYTES)
}

fn recv_message(
    endpoint: Handle,
    data: &mut [u8],
    control: &mut [u8],
) -> Result<(usize, u32), Errno> {
    let mut message = Message {
        data: data.as_mut_ptr() as u64,
        data_len: data.len() as u64,
        control: control.as_mut_ptr() as u64,
        control_len: control.len() as u64,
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
    Ok((result as usize, message.handle_count))
}

/// Receive one byte and one `SCM_RIGHTS` handle.
fn recv_handle(endpoint: Handle) -> Result<(u8, Handle), Errno> {
    let mut data = [0u8; 1];
    let mut control = [0u8; CONTROL_BYTES as usize];
    let (copied, handles) = recv_message(endpoint, &mut data, &mut control)?;
    if copied != 1 || handles != 1 {
        return Err(Errno::EINVAL);
    }
    let len = u32::from_ne_bytes(control[0..4].try_into().map_err(|_| Errno::EINVAL)?);
    let level = u32::from_ne_bytes(control[4..8].try_into().map_err(|_| Errno::EINVAL)?);
    let kind = u32::from_ne_bytes(control[8..12].try_into().map_err(|_| Errno::EINVAL)?);
    let count = u32::from_ne_bytes(control[12..16].try_into().map_err(|_| Errno::EINVAL)?);
    let handle = u32::from_ne_bytes(control[16..20].try_into().map_err(|_| Errno::EINVAL)?);
    if len != CONTROL_BYTES || level != SOL_SOCKET || kind != SCM_RIGHTS || count != 1 {
        return Err(Errno::EINVAL);
    }
    Ok((data[0], Handle(handle)))
}

/// Receive one plain byte; no control is expected.
fn recv_byte(endpoint: Handle) -> Result<u8, Errno> {
    let mut data = [0u8; 1];
    let (copied, handles) = recv_message(endpoint, &mut data, &mut [])?;
    if copied != 1 || handles != 0 {
        return Err(Errno::EINVAL);
    }
    Ok(data[0])
}

fn recv_handle_deadline(endpoint: Handle, timeout_ms: u64) -> Result<(u8, Handle), Errno> {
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

fn recv_byte_deadline(endpoint: Handle, timeout_ms: u64) -> Result<u8, Errno> {
    let deadline = now_ms().saturating_add(timeout_ms);
    loop {
        match recv_byte(endpoint) {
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

/// True once both the pair and queued-handle counters are back at `baseline`.
fn wait_baseline(baseline: &Stats) -> Result<bool, Errno> {
    let deadline = now_ms().saturating_add(BASELINE_TIMEOUT_MS);
    loop {
        let current = stats()?;
        if current.pairs <= baseline.pairs && current.pending <= baseline.pending {
            return Ok(true);
        }
        if now_ms() >= deadline {
            return Ok(false);
        }
        let _ = nanosleep(10_000_000);
    }
}

/// True once the queued-handle counter is back at `baseline`.
fn wait_pending(baseline: &Stats) -> Result<bool, Errno> {
    let deadline = now_ms().saturating_add(BASELINE_TIMEOUT_MS);
    loop {
        let current = stats()?;
        if current.pending <= baseline.pending {
            return Ok(true);
        }
        if now_ms() >= deadline {
            return Ok(false);
        }
        let _ = nanosleep(10_000_000);
    }
}

fn writer(_arg: usize) {
    let endpoint = Handle(WRITE_ENDPOINT.load(Ordering::Acquire));
    while !STOP.load(Ordering::Acquire) {
        let started = now_ns();
        match send_byte(endpoint, b'.') {
            Ok(1) => {
                let elapsed = now_ns().saturating_sub(started);
                MAX_WRITE_NS.fetch_max(elapsed, Ordering::AcqRel);
                WRITE_COUNT.fetch_add(1, Ordering::AcqRel);
            }
            Ok(_) => {
                PLAIN_FAILED.store(true, Ordering::Release);
                break;
            }
            Err(Errno::EAGAIN) => yield_now(),
            Err(_) => {
                PLAIN_FAILED.store(true, Ordering::Release);
                break;
            }
        }
    }
}

/// R03: the collector sleeps with no rights in flight and wakes on a real rights event.
fn idle_probe() -> Result<bool, Errno> {
    let baseline = stats()?;
    let (left, right) = pair(O_NONBLOCK)?;
    let _ = nanosleep(IDLE_NS);
    println!("s910: idle probe");
    let _ = collect()?;
    println!("s910: rights wake probe");
    send_handle(left, left, b'I')?;
    let _ = nanosleep(RIGHTS_WAKE_NS);
    let _ = collect()?;
    let (byte, received) = recv_handle_deadline(right, RECV_TIMEOUT_MS)?;
    handle_close(received)?;
    handle_close(left)?;
    handle_close(right)?;
    Ok(byte == b'I' && wait_baseline(&baseline)?)
}

/// R01/R04: a plain send on an independent pair is not serialised by the rights collector.
fn plain_path() -> Result<bool, Errno> {
    let baseline = stats()?;
    let payload = pair(O_NONBLOCK)?;
    let mut handles: Vec<Handle> = Vec::new();
    handles
        .try_reserve(PLAIN_PAIRS.saturating_mul(2))
        .map_err(|_| Errno::ENOMEM)?;
    for _ in 0..PLAIN_PAIRS {
        let (left, right) = pair(O_NONBLOCK)?;
        for _ in 0..PLAIN_RECORDS {
            send_handle(left, payload.0, b'P')?;
        }
        handles.push(left);
        handles.push(right);
    }
    let (write_left, write_right) = pair(O_NONBLOCK)?;
    WRITE_ENDPOINT.store(write_left.0, Ordering::Release);
    STOP.store(false, Ordering::Release);
    PLAIN_FAILED.store(false, Ordering::Release);
    WRITE_COUNT.store(0, Ordering::Release);
    MAX_WRITE_NS.store(0, Ordering::Release);
    let worker = thread::spawn(writer, 0, STACK_SIZE)?;
    let start = now_ms();
    while WRITE_COUNT.load(Ordering::Acquire) == 0 && now_ms().saturating_sub(start) < 1_000 {
        yield_now();
    }
    let before = WRITE_COUNT.load(Ordering::Acquire);
    let collect_started = now_ns();
    let _ = collect()?;
    let collect_ns = now_ns().saturating_sub(collect_started);
    let after = WRITE_COUNT.load(Ordering::Acquire);
    STOP.store(true, Ordering::Release);
    let _ = worker.join();
    let during = after.saturating_sub(before);
    let collect_us = collect_ns / 1_000;
    let max_write_us = MAX_WRITE_NS.load(Ordering::Acquire) / 1_000;
    let writes = WRITE_COUNT.load(Ordering::Acquire);
    let failed = PLAIN_FAILED.load(Ordering::Acquire);
    println!(
        "s910: plain pairs={} records={} during={} writes={} max_write_us={} collect_us={}",
        PLAIN_PAIRS, PLAIN_RECORDS, during, writes, max_write_us, collect_us,
    );
    for handle in handles {
        handle_close(handle)?;
    }
    handle_close(write_left)?;
    handle_close(write_right)?;
    let pending_clean = wait_pending(&baseline)?;
    handle_close(payload.0)?;
    handle_close(payload.1)?;
    let clean = wait_baseline(&baseline)?;
    Ok(!failed
        && collect_us >= MIN_COLLECT_US
        && during >= MIN_SENDS_DURING_PASS
        && pending_clean
        && clean)
}

/// R02: transfer, final close ordering and ownership accounting.
fn rights_correctness() -> Result<bool, Errno> {
    let baseline = stats()?;
    let (left, right) = pair(O_NONBLOCK)?;
    let (payload_left, payload_right) = pair(O_NONBLOCK)?;
    send_handle(left, payload_left, b'X')?;
    let (byte, received) = recv_handle_deadline(right, RECV_TIMEOUT_MS)?;
    let forwarded = send_byte(received, b'Y')? == 1;
    let echoed = recv_byte_deadline(payload_right, RECV_TIMEOUT_MS)?;
    handle_close(received)?;
    handle_close(payload_left)?;
    let mut data = [0u8; 1];
    let eof = recv_message(payload_right, &mut data, &mut [])? == (0, 0);
    handle_close(left)?;
    handle_close(right)?;
    handle_close(payload_right)?;
    let clean = wait_baseline(&baseline)?;
    println!(
        "s910: rights transfer={} echo={} eof={} pending_clean={}",
        u8::from(byte == b'X' && forwarded),
        u8::from(echoed == b'Y'),
        u8::from(eof),
        u8::from(clean),
    );
    Ok(byte == b'X' && forwarded && echoed == b'Y' && eof && clean)
}

fn run() -> Result<bool, Errno> {
    let idle = idle_probe()?;
    let plain = plain_path()?;
    let rights = rights_correctness()?;
    Ok(idle && plain && rights)
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(true) => {
            println!("s910: ok");
            0
        }
        Ok(false) => {
            println!("s910: fail");
            1
        }
        Err(error) => {
            println!("s910: error {error:?}");
            1
        }
    }
}
