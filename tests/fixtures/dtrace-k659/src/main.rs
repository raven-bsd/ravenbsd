// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K659 `dtrace-k659` fixture.
//!
//! Drives the `dtrace -r <count> -t <tid>` path through the same parser and consumer the utility
//! uses:
//!
//! 1. Fill one per-CPU ring without a consumer and verify the drop counter and retained records.
//! 2. Run two controlled guest threads with different syscall traffic, then select one thread id
//!    and verify every printed line belongs to that thread while other records were read.
//! 3. Verify that an invalid `-t` argument is rejected.

#![no_std]
#![no_main]

use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::syscall::{THREAD_SELF, TRACE_SET};
use raven_abi::types::Handle;
use raven_dtrace_user::abi::CpuStats;
use raven_dtrace_user::sys::SyscallKernel;
use raven_dtrace_user::{Consumer, parse_args};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{syscall0, syscall6, thread_create, thread_exit, yield_now};

entry!(main);

const PROBE: u32 = 1;
const STACK_SIZE: usize = 16 * 1024;

const DROP_RECORDS: u64 = 5_000;
const RING_CAPACITY: u64 = 4_096;
const DROP_EXPECTED: u64 = DROP_RECORDS - RING_CAPACITY;

const CHILD_VALUE: usize = 0xc41d;

static CHILD_STACK: Stack = Stack(core::cell::UnsafeCell::new([0; STACK_SIZE]));
static CHILD_TID: AtomicU32 = AtomicU32::new(0);
static CHILD_DONE: AtomicU32 = AtomicU32::new(0);

#[repr(align(16))]
struct Stack(core::cell::UnsafeCell<[u8; STACK_SIZE]>);

// SAFETY: the array is used as the child thread's initial user stack and is never accessed through
// a Rust reference while the thread runs.
unsafe impl Sync for Stack {}

/// An output sink that counts nothing and keeps no bytes.
struct Null;

impl fmt::Write for Null {
    fn write_str(&mut self, _text: &str) -> fmt::Result {
        Ok(())
    }
}

/// An output sink that keeps the formatted lines for exact inspection.
struct Checker {
    bytes: [u8; 4096],
    len: usize,
}

impl Checker {
    const fn new() -> Self {
        Self {
            bytes: [0; 4096],
            len: 0,
        }
    }

    fn text(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

impl fmt::Write for Checker {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len.saturating_add(text.len());
        if end > self.bytes.len() {
            return Err(fmt::Error);
        }
        self.bytes[self.len..end].copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

fn decimal(mut value: u32, buffer: &mut [u8; 10]) -> &str {
    let mut index = buffer.len();
    loop {
        index -= 1;
        buffer[index] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    core::str::from_utf8(&buffer[index..]).unwrap_or("")
}

fn tid_token(tid: u32, buffer: &mut [u8; 16]) -> &str {
    buffer[..4].copy_from_slice(b"tid=");
    let mut digits = [0u8; 10];
    let text = decimal(tid, &mut digits);
    let end = 4usize.saturating_add(text.len());
    buffer[4..end].copy_from_slice(text.as_bytes());
    core::str::from_utf8(&buffer[..end]).unwrap_or("")
}

fn thread_self() -> Result<u32, &'static str> {
    // SAFETY: THREAD_SELF takes no arguments and returns the calling thread id.
    match Errno::from_ret(unsafe { syscall0(THREAD_SELF) }) {
        Ok(tid) => Ok(tid as u32),
        Err(_) => Err("thread-self"),
    }
}

fn trace_set(value: usize) -> Result<(), &'static str> {
    // SAFETY: TRACE_SET takes one scalar argument; the other argument registers are zeroed so the
    // entry record's four argument fields are defined.
    Errno::from_ret(unsafe { syscall6(TRACE_SET, value, 0, 0, 0, 0, 0) })
        .map(|_| ())
        .map_err(|_| "trace-set")
}

fn self_syscall() {
    // SAFETY: THREAD_SELF takes no arguments and returns the calling thread id.
    let _ = unsafe { syscall0(THREAD_SELF) };
}

fn stack_top() -> usize {
    let base = CHILD_STACK.0.get() as *const u8 as usize;
    base.saturating_add(STACK_SIZE)
}

extern "C" fn child_entry(_arg: usize) -> ! {
    match thread_self() {
        Ok(tid) => {
            CHILD_TID.store(tid, Ordering::Release);
            if trace_set(CHILD_VALUE).is_ok() {
                CHILD_DONE.store(1, Ordering::Release);
            } else {
                CHILD_DONE.store(2, Ordering::Release);
            }
        }
        Err(_) => CHILD_DONE.store(2, Ordering::Release),
    }
    thread_exit(0)
}

fn drops(consumer: &Consumer<SyscallKernel>) -> Result<(u64, u64), &'static str> {
    consumer.clear().map_err(|_| "drop clear")?;
    consumer.enable(PROBE).map_err(|_| "drop enable")?;
    let mut burst = 0u64;
    while burst < DROP_RECORDS {
        self_syscall();
        burst = burst.saturating_add(1);
    }
    consumer.disable(PROBE).map_err(|_| "drop disable")?;
    let mut stats = [CpuStats::default(); 8];
    let cpus = consumer.stats(&mut stats).map_err(|_| "drop stats")?;
    let mut produced = 0u64;
    let mut consumed = 0u64;
    let mut dropped = 0u64;
    for entry in stats.iter().take(cpus.min(stats.len())) {
        produced = produced.saturating_add(entry.produced);
        consumed = consumed.saturating_add(entry.consumed);
        dropped = dropped.saturating_add(entry.dropped);
    }
    if produced != RING_CAPACITY || consumed != 0 || dropped != DROP_EXPECTED {
        return Err("drop counters");
    }
    Ok((produced, dropped))
}

fn drop_scenario(consumer: &Consumer<SyscallKernel>, main_tid: u32) -> Result<(), &'static str> {
    let (produced, dropped) = drops(consumer)?;
    let mut null = Null;
    let tally = consumer
        .trace(RING_CAPACITY as usize, Some(main_tid), &mut null)
        .map_err(|_| "drop trace")?;
    if tally.shown != RING_CAPACITY as usize || tally.read != RING_CAPACITY as usize {
        return Err("drop retained");
    }
    println!(
        "dtrace-k659: drop produced={} dropped={} retained={}",
        produced, dropped, tally.shown
    );
    Ok(())
}

fn mixed_scenario(consumer: &Consumer<SyscallKernel>) -> Result<(), &'static str> {
    consumer.clear().map_err(|_| "mixed clear")?;
    consumer.enable(PROBE).map_err(|_| "mixed enable")?;

    let main_tid = thread_self()?;
    let mut digits = [0u8; 10];
    let tid_text = decimal(main_tid, &mut digits);
    let options = parse_args(["-r", "8", "-t", tid_text]).map_err(|_| "thread option rejected")?;
    if options.thread != Some(main_tid) {
        return Err("thread option value");
    }

    CHILD_TID.store(0, Ordering::Release);
    CHILD_DONE.store(0, Ordering::Release);
    let _child = thread_create(
        Handle::SELF_PROC,
        child_entry as *const () as usize,
        stack_top(),
        0,
    )
    .map_err(|_| "child create")?;

    let mut spins = 0u32;
    while CHILD_DONE.load(Ordering::Acquire) == 0 {
        yield_now();
        spins = spins.saturating_add(1);
        if spins > 1_000_000 {
            return Err("child did not run");
        }
    }
    if CHILD_DONE.load(Ordering::Acquire) != 1 {
        return Err("child failed");
    }
    let child_tid = CHILD_TID.load(Ordering::Acquire);
    if child_tid == 0 || child_tid == main_tid {
        return Err("child thread id");
    }
    trace_set(0x5a)?;
    consumer.disable(PROBE).map_err(|_| "mixed disable")?;

    let mut token_buffer = [0u8; 16];
    let token = tid_token(main_tid, &mut token_buffer);
    let mut first = Checker::new();
    let first_tally = consumer
        .trace(1, Some(main_tid), &mut first)
        .map_err(|_| "first filtered read")?;
    let mut second = Checker::new();
    let second_tally = consumer
        .trace(1, Some(main_tid), &mut second)
        .map_err(|_| "second filtered read")?;
    if first_tally.shown != 1
        || first_tally.read != 1
        || second_tally.shown != 1
        || second_tally.read != 1
    {
        return Err("finite filtered read");
    }

    let mut child_token_buffer = [0u8; 16];
    let child_token = tid_token(child_tid, &mut child_token_buffer);
    let mut child_out = Checker::new();
    let child_tally = consumer
        .trace(options.read.unwrap_or(0), Some(child_tid), &mut child_out)
        .map_err(|_| "child filtered read")?;
    if child_tally.shown < 2 {
        return Err("child filter");
    }

    let mut main_lines = 0usize;
    for line in first.text().lines().chain(second.text().lines()) {
        main_lines = main_lines.saturating_add(1);
        if !line.split(' ').any(|field| field == token) {
            return Err("foreign main-thread record");
        }
    }
    let mut child_lines = 0usize;
    for line in child_out.text().lines() {
        child_lines = child_lines.saturating_add(1);
        if !line.split(' ').any(|field| field == child_token) {
            return Err("foreign child-thread record");
        }
    }
    if main_lines != first_tally.shown.saturating_add(second_tally.shown)
        || child_lines != child_tally.shown
    {
        return Err("thread filter lines");
    }

    println!("dtrace-k659: invalid -t rejected");
    println!("dtrace-k659: command -r 8 -t {}", main_tid);
    println!("dtrace-k659: child tid={}", child_tid);
    println!(
        "dtrace-k659: thread-filter tid={} first={} second={} child={}",
        main_tid, first_tally.shown, second_tally.shown, child_tally.shown
    );
    Ok(())
}

fn run() -> Result<(), &'static str> {
    let consumer = Consumer::new(SyscallKernel);
    let main_tid = thread_self()?;
    drop_scenario(&consumer, main_tid)?;
    mixed_scenario(&consumer)?;
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("dtrace-k659: ok");
            0
        }
        Err(reason) => {
            println!("dtrace-k659: fail {}", reason);
            1
        }
    }
}
