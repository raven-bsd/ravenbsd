// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S912 native-pipe fixture.
//!
//! One pipe ring is driven through the production pipe ABI: a fan-out row with four blocked
//! readers and one byte per write, a progress-chain row where one write feeds two small reads,
//! the `PIPE_BUF` atomic row (a blocked 4096-byte write must not partially enter the ring), a
//! blocked-writer row larger than the ring, an EOF row with two blocked readers, and two
//! concurrent atomic writers.  The kernel prints `s912: pipe ...` counters when a pipe is
//! destroyed, so the qtest can assert wakes per chunk and hold time on the exact ring.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, clock};
use raven_rt::entry;
use raven_rt::event::{EventQueue, EvqEvent, WRITABLE};
use raven_rt::pipe::pipe;
use raven_rt::println;
use raven_rt::sys::{clock_get, handle_close, nanosleep, read, write, yield_now};
use raven_rt::thread;

entry!(main);

const RING: usize = 64 * 1024;
const ATOMIC: usize = 4096;
const HOLD_BACK: usize = 1024;
const BULK: usize = 72 * 1024;
const STACK_SIZE: usize = 64 * 1024;
const FANOUT_READERS: u32 = 4;
const CHAIN_READERS: u32 = 2;
const EOF_READERS: u32 = 2;
const PATTERN_READERS: u32 = 2;

static READ_HANDLE: AtomicU32 = AtomicU32::new(0);
static WRITE_HANDLE: AtomicU32 = AtomicU32::new(0);
static READY: AtomicU32 = AtomicU32::new(0);
static GOT: AtomicU32 = AtomicU32::new(0);
static EOF_COUNT: AtomicU32 = AtomicU32::new(0);
static FAILED: AtomicBool = AtomicBool::new(false);
static ATOMIC_DONE: AtomicBool = AtomicBool::new(false);
static BULK_DONE: AtomicBool = AtomicBool::new(false);
static WRITERS_DONE: AtomicU32 = AtomicU32::new(0);

static BULK_BYTES: [u8; BULK] = [0x5a; BULK];

fn now_ms() -> u64 {
    let time = match clock_get(clock::MONOTONIC) {
        Ok(time) => time,
        Err(_) => return 0,
    };
    u64::try_from(time.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1000)
        .saturating_add(u64::try_from(time.tv_nsec).unwrap_or(0) / 1_000_000)
}

fn wait_for(condition: impl Fn() -> bool, timeout_ms: u64) -> bool {
    let deadline = now_ms().saturating_add(timeout_ms);
    loop {
        if condition() {
            return true;
        }
        if now_ms() >= deadline {
            return false;
        }
        yield_now();
    }
}

fn reset() {
    READY.store(0, Ordering::Release);
    GOT.store(0, Ordering::Release);
    EOF_COUNT.store(0, Ordering::Release);
    FAILED.store(false, Ordering::Release);
    ATOMIC_DONE.store(false, Ordering::Release);
    BULK_DONE.store(false, Ordering::Release);
    WRITERS_DONE.store(0, Ordering::Release);
}

fn fail() {
    FAILED.store(true, Ordering::Release);
}

fn reader_byte(_arg: usize) {
    let handle = Handle(READ_HANDLE.load(Ordering::Acquire));
    let mut byte = [0u8; 1];
    READY.fetch_add(1, Ordering::Release);
    match read(handle, &mut byte) {
        Ok(1) => {
            GOT.fetch_add(1, Ordering::Release);
        }
        Ok(0) => {
            EOF_COUNT.fetch_add(1, Ordering::Release);
        }
        _ => fail(),
    }
}

fn reader_word(_arg: usize) {
    let handle = Handle(READ_HANDLE.load(Ordering::Acquire));
    let mut word = [0u8; 4];
    READY.fetch_add(1, Ordering::Release);
    match read(handle, &mut word) {
        Ok(4) if word.iter().all(|byte| *byte == 0x33) => {
            GOT.fetch_add(1, Ordering::Release);
        }
        _ => fail(),
    }
}

fn atomic_writer(_arg: usize) {
    let handle = Handle(WRITE_HANDLE.load(Ordering::Acquire));
    let bytes = [0xa5u8; ATOMIC];
    match write(handle, &bytes) {
        Ok(ATOMIC) => ATOMIC_DONE.store(true, Ordering::Release),
        _ => fail(),
    }
}

fn bulk_writer(_arg: usize) {
    let handle = Handle(WRITE_HANDLE.load(Ordering::Acquire));
    match write(handle, &BULK_BYTES) {
        Ok(BULK) => BULK_DONE.store(true, Ordering::Release),
        _ => fail(),
    }
}

fn pattern_writer(arg: usize) {
    let handle = Handle(WRITE_HANDLE.load(Ordering::Acquire));
    let byte = if arg == 0 { 0x11 } else { 0x22 };
    let bytes = [byte; ATOMIC];
    match write(handle, &bytes) {
        Ok(ATOMIC) => {
            WRITERS_DONE.fetch_add(1, Ordering::Release);
        }
        _ => fail(),
    }
}

fn join_all(mut workers: Vec<thread::Thread>) {
    for worker in workers.drain(..) {
        if worker.join().is_err() {
            fail();
        }
    }
}

fn spawn(workers: &mut Vec<thread::Thread>, function: fn(usize), arg: usize) -> bool {
    match thread::spawn(function, arg, STACK_SIZE) {
        Ok(worker) => {
            workers.push(worker);
            true
        }
        Err(_) => {
            fail();
            false
        }
    }
}

/// R01/R03: four blocked readers; each one-byte write must wake exactly one of them.
fn fanout() -> Result<bool, Errno> {
    reset();
    let (reader, writer) = pipe()?;
    READ_HANDLE.store(reader.0, Ordering::Release);
    WRITE_HANDLE.store(writer.0, Ordering::Release);
    println!("s912: fanout start");
    let mut workers = Vec::new();
    for _ in 0..FANOUT_READERS {
        if !spawn(&mut workers, reader_byte, 0) {
            break;
        }
    }
    let seated = wait_for(|| READY.load(Ordering::Acquire) == FANOUT_READERS, 5_000);
    // Let every reader reach the wait queue before the first write; the rows are about wake
    // fan-out, so a reader that has not blocked yet is not part of the measured set.
    if seated {
        let _ = nanosleep(100_000_000);
    }
    for index in 0..FANOUT_READERS {
        if !seated {
            break;
        }
        let byte = [index as u8];
        if write(writer, &byte) != Ok(1) {
            fail();
            break;
        }
        let _ = nanosleep(10_000_000);
    }
    let completed = wait_for(|| GOT.load(Ordering::Acquire) >= FANOUT_READERS, 5_000);
    join_all(workers);
    let got = GOT.load(Ordering::Acquire);
    let eof = EOF_COUNT.load(Ordering::Acquire);
    let failed = FAILED.load(Ordering::Acquire);
    handle_close(reader)?;
    handle_close(writer)?;
    println!("s912: fanout got={got} eof={eof} fail={}", u8::from(failed));
    Ok(seated && completed && got == FANOUT_READERS && eof == 0 && !failed)
}

/// R02/R03: one 8-byte write feeds two 4-byte reads; the first reader must wake the next one
/// while data is still in the ring.
fn chain() -> Result<bool, Errno> {
    reset();
    let (reader, writer) = pipe()?;
    READ_HANDLE.store(reader.0, Ordering::Release);
    let mut workers = Vec::new();
    for _ in 0..CHAIN_READERS {
        if !spawn(&mut workers, reader_word, 0) {
            break;
        }
    }
    let seated = wait_for(|| READY.load(Ordering::Acquire) == CHAIN_READERS, 5_000);
    if seated {
        let _ = nanosleep(100_000_000);
    }
    let bytes = [0x33u8; 8];
    let written = if seated {
        write(writer, &bytes) == Ok(8)
    } else {
        false
    };
    let completed = wait_for(|| GOT.load(Ordering::Acquire) >= CHAIN_READERS, 5_000);
    join_all(workers);
    let got = GOT.load(Ordering::Acquire);
    let failed = FAILED.load(Ordering::Acquire);
    handle_close(reader)?;
    handle_close(writer)?;
    println!(
        "s912: chain written={} got={got} fail={}",
        u8::from(written),
        u8::from(failed)
    );
    Ok(written && completed && got == CHAIN_READERS && !failed)
}

/// True when the write end reports `WRITABLE` within the probe window.
fn write_writable(handle: Handle) -> Result<bool, Errno> {
    let queue = EventQueue::create()?;
    queue.add(handle, WRITABLE, 1)?;
    let mut events = [EvqEvent::default(); 1];
    let count = queue.wait(&mut events, 10_000_000)?;
    handle_close(queue.handle())?;
    let writable = count > 0
        && events
            .first()
            .is_some_and(|event| event.events & WRITABLE != 0);
    Ok(writable)
}

/// R02: a blocked write of exactly `PIPE_BUF` bytes must not enter the ring in parts.
///
/// The ring is filled to leave `HOLD_BACK` bytes.  A 4096-byte writer then has to wait for the
/// full block, so the write end stays `WRITABLE`; the current partial-write path would consume
/// the 1024 bytes and make the end non-writable.
fn pipe_buf() -> Result<bool, Errno> {
    reset();
    let (reader, writer) = pipe()?;
    let fill = RING - HOLD_BACK;
    let zeros = [0u8; ATOMIC];
    let mut left = fill;
    while left > 0 {
        let chunk = left.min(ATOMIC);
        if write(writer, zeros.get(..chunk).unwrap_or(&[])) != Ok(chunk) {
            fail();
            break;
        }
        left = left.saturating_sub(chunk);
    }
    READ_HANDLE.store(reader.0, Ordering::Release);
    WRITE_HANDLE.store(writer.0, Ordering::Release);
    let mut workers = Vec::new();
    let spawned = spawn(&mut workers, atomic_writer, 0);
    let _ = nanosleep(100_000_000);
    let writable = match write_writable(writer) {
        Ok(value) => value,
        Err(_) => {
            fail();
            false
        }
    };
    let mut buffer = [0u8; ATOMIC];
    let mut drained = 0usize;
    let mut zeros_ok = true;
    while drained < fill {
        let chunk = (fill - drained).min(ATOMIC);
        match read(reader, buffer.get_mut(..chunk).unwrap_or(&mut [])) {
            Ok(count) if count == chunk => {
                zeros_ok &= buffer
                    .get(..count)
                    .is_some_and(|bytes| bytes.iter().all(|b| *b == 0));
                drained = drained.saturating_add(count);
            }
            _ => {
                fail();
                break;
            }
        }
    }
    let mut block = [0u8; ATOMIC];
    let block_len = match read(reader, &mut block) {
        Ok(count) => count,
        Err(_) => {
            fail();
            0
        }
    };
    let block_ok = block_len == ATOMIC && block.iter().all(|byte| *byte == 0xa5);
    join_all(workers);
    let atomic_done = ATOMIC_DONE.load(Ordering::Acquire);
    let failed = FAILED.load(Ordering::Acquire);
    handle_close(reader)?;
    handle_close(writer)?;
    println!(
        "s912: pipe_buf writable={} zeros={} block={block_len} atomic={} fail={}",
        u8::from(writable),
        u8::from(zeros_ok),
        u8::from(atomic_done),
        u8::from(failed)
    );
    Ok(spawned && writable && zeros_ok && block_ok && atomic_done && !failed)
}

/// R02/R03: a writer larger than the ring blocks and makes progress as the reader drains.
fn bulk() -> Result<bool, Errno> {
    reset();
    let (reader, writer) = pipe()?;
    READ_HANDLE.store(reader.0, Ordering::Release);
    WRITE_HANDLE.store(writer.0, Ordering::Release);
    let mut workers = Vec::new();
    let spawned = spawn(&mut workers, bulk_writer, 0);
    let mut buffer = [0u8; ATOMIC];
    let mut received = 0usize;
    let mut pattern_ok = true;
    while received < BULK {
        match read(reader, &mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                pattern_ok &= buffer
                    .get(..count)
                    .is_some_and(|bytes| bytes.iter().all(|byte| *byte == 0x5a));
                received = received.saturating_add(count);
            }
            Err(_) => {
                fail();
                break;
            }
        }
    }
    join_all(workers);
    let done = BULK_DONE.load(Ordering::Acquire);
    let failed = FAILED.load(Ordering::Acquire);
    handle_close(reader)?;
    handle_close(writer)?;
    println!(
        "s912: bulk bytes={received} pattern={} done={} fail={}",
        u8::from(pattern_ok),
        u8::from(done),
        u8::from(failed)
    );
    Ok(spawned && received == BULK && pattern_ok && done && !failed)
}

/// R02: one byte reaches one blocked reader, the last writer close reaches the other with EOF.
fn eof() -> Result<bool, Errno> {
    reset();
    let (reader, writer) = pipe()?;
    READ_HANDLE.store(reader.0, Ordering::Release);
    let mut workers = Vec::new();
    for _ in 0..EOF_READERS {
        if !spawn(&mut workers, reader_byte, 0) {
            break;
        }
    }
    let seated = wait_for(|| READY.load(Ordering::Acquire) == EOF_READERS, 5_000);
    if seated {
        let _ = nanosleep(100_000_000);
    }
    let wrote = seated && write(writer, &[0x7e]) == Ok(1);
    let _ = nanosleep(20_000_000);
    handle_close(writer)?;
    let completed = wait_for(
        || GOT.load(Ordering::Acquire) + EOF_COUNT.load(Ordering::Acquire) >= EOF_READERS,
        5_000,
    );
    join_all(workers);
    let got = GOT.load(Ordering::Acquire);
    let empty = EOF_COUNT.load(Ordering::Acquire);
    let failed = FAILED.load(Ordering::Acquire);
    handle_close(reader)?;
    println!("s912: eof data={got} eof={empty} fail={}", u8::from(failed));
    Ok(wrote && completed && got == 1 && empty == 1 && !failed)
}

/// R02/R03: two concurrent atomic writers each land as one intact 4096-byte block.
fn writers() -> Result<bool, Errno> {
    reset();
    let (reader, writer) = pipe()?;
    READ_HANDLE.store(reader.0, Ordering::Release);
    WRITE_HANDLE.store(writer.0, Ordering::Release);
    let mut workers = Vec::new();
    for index in 0..PATTERN_READERS {
        if !spawn(&mut workers, pattern_writer, index as usize) {
            break;
        }
    }
    let completed = wait_for(
        || WRITERS_DONE.load(Ordering::Acquire) == PATTERN_READERS,
        5_000,
    );
    join_all(workers);
    let mut first = [0u8; ATOMIC];
    let mut second = [0u8; ATOMIC];
    let read_first = read(reader, &mut first) == Ok(ATOMIC);
    let read_second = read(reader, &mut second) == Ok(ATOMIC);
    let homogeneous = |bytes: &[u8]| {
        bytes.iter().all(|byte| *byte == 0x11) || bytes.iter().all(|byte| *byte == 0x22)
    };
    let blocks = read_first
        && read_second
        && homogeneous(&first)
        && homogeneous(&second)
        && first.first() != second.first();
    let failed = FAILED.load(Ordering::Acquire);
    handle_close(reader)?;
    handle_close(writer)?;
    println!(
        "s912: writers blocks={} fail={}",
        u8::from(blocks),
        u8::from(failed)
    );
    Ok(completed && blocks && !failed)
}

fn run() -> Result<bool, Errno> {
    let mut ok = fanout()?;
    ok &= chain()?;
    ok &= pipe_buf()?;
    ok &= bulk()?;
    ok &= eof()?;
    ok &= writers()?;
    println!("s912: ok={}", u8::from(ok));
    Ok(ok)
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(true) => {
            println!("s912: ok");
            0
        }
        Ok(false) => {
            println!("s912: fail");
            1
        }
        Err(error) => {
            println!("s912: error {error:?}");
            1
        }
    }
}
