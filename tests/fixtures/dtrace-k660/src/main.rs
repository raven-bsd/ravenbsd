// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K660 `dtrace-k660` fixture.
//!
//! Drives the native `syscall:::return` probe through the same consumer and formatter the
//! `dtrace` utility uses:
//!
//! 1. One successful and one failing syscall: the return records carry the raw return value and
//!    the errno, and the guest formatter prints the syscall, thread, return value and errno.
//! 2. Two guest threads interleave syscalls; every return record pairs with an earlier entry
//!    record of the same thread and syscall, and `THREAD_SELF` returns the calling thread id.
//! 3. A thread-filtered read shows only the child's entry and return records.
//! 4. A return-only burst overflows one per-CPU ring and the drop counter reports the loss.

#![no_std]
#![no_main]

use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::syscall::{THREAD_SELF, TRACE_SET};
use raven_abi::types::Handle;
use raven_dtrace_user::abi::{
    CpuStats, ProbeInfo, Record, SYSCALL_ENTRY_ID, SYSCALL_RETURN_ID, name, provider,
};
use raven_dtrace_user::sys::SyscallKernel;
use raven_dtrace_user::{Consumer, format_record};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{syscall0, syscall6, thread_create_ex, thread_exit, yield_now};

entry!(main);

/// Syscall number outside the native table: the dispatcher returns `ENOSYS`.
const UNKNOWN_SYSCALL: usize = 0x7fff;
/// The `ENOSYS` value the failing call must report.
const ENOSYS: u64 = Errno::ENOSYS.0 as u64;

const RING_CAPACITY: u64 = 4_096;
const BURST_RECORDS: u64 = 5_000;
const DROP_EXPECTED: u64 = BURST_RECORDS - RING_CAPACITY;

const CHILD_VALUE: usize = 0xc66;
const STACK_SIZE: usize = 16 * 1024;

static CHILD_STACK: Stack = Stack(core::cell::UnsafeCell::new([0; STACK_SIZE]));
static CHILD_TID: AtomicU32 = AtomicU32::new(0);
/// Cleared by the kernel from `THREAD_EXIT`; `1` means "spawned", `0` means "exited".
static CHILD_DONE: AtomicU32 = AtomicU32::new(1);
static CHILD_STATUS: AtomicU32 = AtomicU32::new(0);

#[repr(align(16))]
struct Stack(core::cell::UnsafeCell<[u8; STACK_SIZE]>);

// SAFETY: the array is used as the child thread's initial user stack and is never accessed through
// a Rust reference while the thread runs.
unsafe impl Sync for Stack {}

/// An output sink that keeps no bytes.
struct Null;

impl fmt::Write for Null {
    fn write_str(&mut self, _text: &str) -> fmt::Result {
        Ok(())
    }
}

/// An output sink that keeps the formatted lines for exact inspection.
struct Checker {
    bytes: [u8; 2048],
    len: usize,
}

impl Checker {
    const fn new() -> Self {
        Self {
            bytes: [0; 2048],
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

fn thread_self() -> Result<u32, &'static str> {
    // SAFETY: THREAD_SELF takes no arguments and returns the calling thread id.
    match Errno::from_ret(unsafe { syscall0(THREAD_SELF) }) {
        Ok(tid) => Ok(tid as u32),
        Err(_) => Err("thread-self"),
    }
}

fn self_syscall() {
    // SAFETY: THREAD_SELF takes no arguments and returns the calling thread id.
    let _ = unsafe { syscall0(THREAD_SELF) };
}

fn trace_set(value: usize) -> Result<(), &'static str> {
    // SAFETY: TRACE_SET takes one scalar argument; the other registers are zeroed so the entry
    // record's argument fields are defined.
    Errno::from_ret(unsafe { syscall6(TRACE_SET, value, 0, 0, 0, 0, 0) })
        .map(|_| ())
        .map_err(|_| "trace-set")
}

fn unknown_call() {
    // SAFETY: the number is outside the native table, so the dispatcher returns `ENOSYS` without
    // reading any argument.
    let _ = unsafe { syscall6(UNKNOWN_SYSCALL, 0, 0, 0, 0, 0, 0) };
}

extern "C" fn child_entry(_arg: usize) -> ! {
    let status = match thread_self() {
        Ok(tid) => {
            CHILD_TID.store(tid, Ordering::Release);
            if trace_set(CHILD_VALUE).is_ok() {
                1
            } else {
                2
            }
        }
        Err(_) => 2,
    };
    CHILD_STATUS.store(status, Ordering::Release);
    unknown_call();
    thread_exit(0)
}

fn stack_top() -> usize {
    let base = CHILD_STACK.0.get() as *const u8 as usize;
    base.saturating_add(STACK_SIZE)
}

fn spawn_child() -> Result<(), &'static str> {
    CHILD_TID.store(0, Ordering::Release);
    CHILD_STATUS.store(0, Ordering::Release);
    CHILD_DONE.store(1, Ordering::Release);
    thread_create_ex(
        Handle::SELF_PROC,
        child_entry as *const () as usize,
        stack_top(),
        0,
        &CHILD_DONE as *const AtomicU32 as usize,
    )
    .map(|_| ())
    .map_err(|_| "child create")
}

fn wait_child() -> Result<(u32, u32), &'static str> {
    let mut spins = 0u32;
    while CHILD_DONE.load(Ordering::Acquire) != 0 {
        yield_now();
        spins = spins.saturating_add(1);
        if spins > 512 {
            return Err("child did not exit");
        }
    }
    let tid = CHILD_TID.load(Ordering::Acquire);
    let status = CHILD_STATUS.load(Ordering::Acquire);
    if tid == 0 {
        return Err("child thread id");
    }
    if status != 1 {
        return Err("child failed");
    }
    Ok((tid, status))
}

/// Read every queued record and hand each one to `visit`.
fn read_all(
    consumer: &Consumer<SyscallKernel>,
    mut visit: impl FnMut(&Record) -> Result<(), &'static str>,
) -> Result<usize, &'static str> {
    let mut buffer = [Record::default(); 32];
    let mut total = 0usize;
    loop {
        let count = consumer.read(&mut buffer).map_err(|_| "read")?;
        if count == 0 {
            break;
        }
        let Some(records) = buffer.get(..count) else {
            return Err("read overrun");
        };
        for record in records {
            visit(record)?;
        }
        total = total.saturating_add(count);
        if total > RING_CAPACITY as usize {
            return Err("read bound");
        }
    }
    Ok(total)
}

fn drops(consumer: &Consumer<SyscallKernel>) -> Result<(u64, u64), &'static str> {
    let mut entries = [CpuStats::default(); 8];
    let cpus = consumer.stats(&mut entries).map_err(|_| "stats")?;
    let mut produced = 0u64;
    let mut consumed = 0u64;
    let mut dropped = 0u64;
    for entry in entries.iter().take(cpus.min(entries.len())) {
        produced = produced.saturating_add(entry.produced);
        consumed = consumed.saturating_add(entry.consumed);
        dropped = dropped.saturating_add(entry.dropped);
    }
    if consumed != 0 {
        return Err("unexpected consumption");
    }
    Ok((produced, dropped))
}

/// Phase 1: one successful and one failing syscall.
fn success_and_failure(
    consumer: &Consumer<SyscallKernel>,
    main_tid: u32,
) -> Result<(), &'static str> {
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    consumer
        .enable(SYSCALL_RETURN_ID)
        .map_err(|_| "enable return")?;
    self_syscall();
    unknown_call();
    consumer
        .disable(SYSCALL_RETURN_ID)
        .map_err(|_| "disable return")?;
    consumer
        .disable(SYSCALL_ENTRY_ID)
        .map_err(|_| "disable entry")?;

    let mut records = [Record::default(); 8];
    let count = consumer.read(&mut records).map_err(|_| "read")?;
    if count != 4 {
        return Err("record count");
    }
    let (entry, returned) = (records[0], records[1]);
    let (failed_entry, failed) = (records[2], records[3]);
    if entry.probe != SYSCALL_ENTRY_ID as u16
        || entry.syscall != THREAD_SELF as u32
        || entry.tid != main_tid
    {
        return Err("success entry");
    }
    if returned.probe != SYSCALL_RETURN_ID as u16
        || returned.syscall != THREAD_SELF as u32
        || returned.tid != main_tid
        || returned.arg0 != u64::from(main_tid)
        || returned.arg1 != 0
    {
        return Err("success return");
    }
    if failed_entry.probe != SYSCALL_ENTRY_ID as u16
        || failed_entry.syscall != UNKNOWN_SYSCALL as u32
    {
        return Err("failure entry");
    }
    if failed.probe != SYSCALL_RETURN_ID as u16
        || failed.syscall != UNKNOWN_SYSCALL as u32
        || failed.tid != main_tid
        || failed.arg0 != (-(ENOSYS as i64)) as u64
        || failed.arg1 != ENOSYS
    {
        return Err("failure return");
    }

    let mut rendered = Checker::new();
    format_record(&entry, &mut rendered).map_err(|_| "format entry")?;
    println!("dtrace-k660: consume {}", rendered.text());
    let mut rendered = Checker::new();
    format_record(&returned, &mut rendered).map_err(|_| "format return")?;
    println!("dtrace-k660: consume {}", rendered.text());
    let mut rendered = Checker::new();
    format_record(&failed, &mut rendered).map_err(|_| "format errno")?;
    println!("dtrace-k660: consume {}", rendered.text());
    if !rendered.text().contains("ret=-78 errno=78") {
        return Err("formatted errno");
    }

    println!(
        "dtrace-k660: success syscall={} tid={} ret={} errno={}",
        THREAD_SELF, main_tid, main_tid, 0
    );
    println!(
        "dtrace-k660: errno syscall={} tid={} ret=-{} errno={}",
        UNKNOWN_SYSCALL, main_tid, ENOSYS, ENOSYS
    );
    Ok(())
}

/// Paired entry/return accounting for the mixed-thread phase.
struct Pairing {
    entries: [(u32, u32); 128],
    entry_count: usize,
    exit_count: usize,
    matched: usize,
    threads: [u32; 4],
}

impl Pairing {
    const fn new() -> Self {
        Self {
            entries: [(0, 0); 128],
            entry_count: 0,
            exit_count: 0,
            matched: 0,
            threads: [0; 4],
        }
    }

    fn note_thread(&mut self, tid: u32) -> Result<(), &'static str> {
        if self.threads.contains(&tid) {
            return Ok(());
        }
        for slot in &mut self.threads {
            if *slot == 0 {
                *slot = tid;
                return Ok(());
            }
        }
        Err("too many threads")
    }

    fn seen_entry(&self, tid: u32, syscall: u32) -> bool {
        self.entries
            .get(..self.entry_count)
            .is_some_and(|entries| entries.contains(&(tid, syscall)))
    }

    fn visit(&mut self, record: &Record) -> Result<(), &'static str> {
        self.note_thread(record.tid)?;
        match record.probe as u32 {
            SYSCALL_ENTRY_ID => {
                let Some(slot) = self.entries.get_mut(self.entry_count) else {
                    return Err("entry overflow");
                };
                *slot = (record.tid, record.syscall);
                self.entry_count += 1;
            }
            SYSCALL_RETURN_ID => {
                if !self.seen_entry(record.tid, record.syscall) {
                    return Err("return without entry");
                }
                self.exit_count += 1;
                self.matched += 1;
                if record.syscall == THREAD_SELF as u32
                    && (record.arg0 != u64::from(record.tid) || record.arg1 != 0)
                {
                    return Err("thread-self return value");
                }
                if record.syscall == UNKNOWN_SYSCALL as u32
                    && (record.arg0 != (-(ENOSYS as i64)) as u64 || record.arg1 != ENOSYS)
                {
                    return Err("unknown-call return value");
                }
            }
            _ => return Err("foreign probe"),
        }
        Ok(())
    }
}

/// Phase 2: two threads interleave syscalls and every return pairs with its entry.
fn interleave(
    consumer: &Consumer<SyscallKernel>,
    main_tid: u32,
) -> Result<u32, &'static str> {
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    consumer
        .enable(SYSCALL_RETURN_ID)
        .map_err(|_| "enable return")?;

    spawn_child()?;
    self_syscall();
    trace_set(0x5a)?;
    unknown_call();
    let (child_tid, _) = wait_child()?;
    if child_tid == main_tid {
        return Err("child thread id");
    }
    consumer
        .disable(SYSCALL_RETURN_ID)
        .map_err(|_| "disable return")?;
    consumer
        .disable(SYSCALL_ENTRY_ID)
        .map_err(|_| "disable entry")?;

    let mut pairing = Pairing::new();
    read_all(consumer, |record| pairing.visit(record))?;
    if pairing.matched == 0 || pairing.matched != pairing.exit_count {
        return Err("unmatched return");
    }
    if !pairing.threads.contains(&main_tid) || !pairing.threads.contains(&child_tid) {
        return Err("thread context");
    }
    println!(
        "dtrace-k660: interleave entry={} exit={} matched={} tid={} child={}",
        pairing.entry_count, pairing.exit_count, pairing.matched, main_tid, child_tid
    );
    Ok(child_tid)
}

/// Phase 3: the thread filter shows only the selected thread's entry and return records.
fn filtered_read(consumer: &Consumer<SyscallKernel>) -> Result<u32, &'static str> {
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    consumer
        .enable(SYSCALL_RETURN_ID)
        .map_err(|_| "enable return")?;
    spawn_child()?;
    let (child_tid, _) = wait_child()?;
    consumer
        .disable(SYSCALL_RETURN_ID)
        .map_err(|_| "disable return")?;
    consumer
        .disable(SYSCALL_ENTRY_ID)
        .map_err(|_| "disable entry")?;

    let mut text = Checker::new();
    let tally = consumer
        .trace(64, Some(child_tid), &mut text)
        .map_err(|_| "filtered trace")?;
    let mut token_buffer = [0u8; 16];
    let token = tid_token(child_tid, &mut token_buffer);
    let mut entries = 0usize;
    let mut exits = 0usize;
    let mut lines = 0usize;
    for line in text.text().lines() {
        lines += 1;
        if !line.split(' ').any(|field| field == token) {
            return Err("foreign thread");
        }
        if line.split(' ').any(|field| field == "probe=1") {
            entries += 1;
        } else if line.split(' ').any(|field| field == "probe=2") {
            exits += 1;
            if !line.contains(" ret=") || !line.contains(" errno=") {
                return Err("missing return fields");
            }
        } else {
            return Err("foreign probe");
        }
    }
    if lines != tally.shown || tally.shown != entries + exits {
        return Err("filtered count");
    }
    if entries != 4 || exits != 3 {
        return Err("filtered records");
    }
    println!(
        "dtrace-k660: filter tid={} shown={} entry={} exit={}",
        child_tid, tally.shown, entries, exits
    );
    Ok(child_tid)
}

/// Phase 4: return-only records overflow the ring and the loss stays visible.
fn overflow(consumer: &Consumer<SyscallKernel>, main_tid: u32) -> Result<(), &'static str> {
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .enable(SYSCALL_RETURN_ID)
        .map_err(|_| "enable return")?;
    let mut burst = 0u64;
    while burst < BURST_RECORDS {
        self_syscall();
        burst = burst.saturating_add(1);
    }
    consumer
        .disable(SYSCALL_RETURN_ID)
        .map_err(|_| "disable return")?;

    let (produced, dropped) = drops(consumer)?;
    if produced != RING_CAPACITY || dropped != DROP_EXPECTED {
        return Err("drop counters");
    }

    let mut null = Null;
    let tally = consumer
        .trace(RING_CAPACITY as usize, Some(main_tid), &mut null)
        .map_err(|_| "drop trace")?;
    if tally.shown != RING_CAPACITY as usize || tally.read != RING_CAPACITY as usize {
        return Err("retained returns");
    }
    println!(
        "dtrace-k660: drop produced={} dropped={} retained={}",
        produced, dropped, tally.shown
    );
    Ok(())
}

/// Format `tid=<tid>` into `buffer` without allocating.
fn tid_token(tid: u32, buffer: &mut [u8; 16]) -> &str {
    buffer[..4].copy_from_slice(b"tid=");
    let mut digits = [0u8; 10];
    let mut value = tid;
    let mut index = digits.len();
    loop {
        index -= 1;
        digits[index] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let text = &digits[index..];
    let end = 4usize.saturating_add(text.len());
    buffer[4..end].copy_from_slice(text);
    core::str::from_utf8(&buffer[..end]).unwrap_or("")
}

fn run() -> Result<(), &'static str> {
    let consumer = Consumer::new(SyscallKernel);
    let main_tid = thread_self()?;

    let mut probes = [ProbeInfo::default(); 8];
    let count = consumer.list_probes(&mut probes).map_err(|_| "probe list")?;
    if count != 2 {
        return Err("probe count");
    }
    let entry = probes.first().ok_or("probe slot")?;
    let returned = probes.get(1).ok_or("probe slot")?;
    if entry.id != SYSCALL_ENTRY_ID
        || provider(entry) != "syscall"
        || name(entry) != "entry"
        || returned.id != SYSCALL_RETURN_ID
        || provider(returned) != "syscall"
        || name(returned) != "return"
    {
        return Err("probe info");
    }
    println!(
        "dtrace-k660: probes={} return={}:{}",
        count,
        provider(returned),
        name(returned)
    );

    success_and_failure(&consumer, main_tid)?;
    interleave(&consumer, main_tid)?;
    filtered_read(&consumer)?;
    overflow(&consumer, main_tid)?;
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("dtrace-k660: ok");
            0
        }
        Err(reason) => {
            println!("dtrace-k660: fail {}", reason);
            1
        }
    }
}
