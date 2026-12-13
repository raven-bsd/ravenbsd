// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S804 aarch64 DTrace collector for the getty/login/brush syscall chain.
//!
//! The service starts after `getty` is up and before the host sends credentials. It arms
//! the S801 syscall entry/return probes with a `pid=1 follow` target, buffers only the
//! direct children of PID 1, and waits for the real `login` (or `brush`) process to
//! appear in the registry. That process names the getty parent exactly; the collector
//! switches the kernel target to `getty follow` and prints the buffered getty records
//! (including the username read) plus every later getty/login/brush record. getty
//! directly spawns both login and brush, so one follow target covers the whole chain.
//!
//! Each record is printed as one line with only identifiers, argument registers, the
//! bounded decoded path, the raw return value and the errno; no payload bytes, password
//! or entropy are printed. A blocked syscall has an entry record and no return record:
//! the validator reports that entry as the last observed operation.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // raw process-info and DTrace control calls; every block is documented

use raven_abi::errno::Errno;
use raven_abi::types::clock;
use raven_dtrace_user::Consumer;
use raven_dtrace_user::abi::{
    CpuStats, Record, SYSCALL_ENTRY_ID, SYSCALL_RETURN_ID, Target, syscall_name,
};
use raven_dtrace_user::sys::SyscallKernel;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{clock_get, nanosleep, syscall3};

entry!(main);

mod process_name;

/// `PROC_SELF_INFO`: writes `[pid, ppid, ...]`.
const PROC_SELF_INFO: usize = 0x35;
/// `PROC_PID_INFO`: writes the identity words and the command name.
const PROC_PID_INFO: usize = 0x3A;
/// Number of words both process-info calls write.
const INFO_WORDS: usize = 41;
/// First word of the command name in the process-info record.
const COMMAND_WORD: usize = 8;
/// Highest pid the bounded prepared-boot registry scan visits.
const SCAN_MAX: u32 = 256;
/// Records read per drain call.
const READ_BATCH: usize = 64;
/// Records retained while the getty parent is still unknown.
const BUFFER_RECORDS: usize = 8192;
/// Collector wall-clock deadline.
const DEADLINE_MS: u64 = 25_000;
/// Sleep between empty drains.
const POLL_NS: u64 = 2_000_000;
/// Maximum record lines printed before the collector stops rendering and only drains.
const MAX_PRINT: u32 = 20_000;

/// One process-registry row.
struct ProcessInfo {
    ppid: u32,
    command: [u8; 128],
    command_len: usize,
}

impl ProcessInfo {
    fn command_is(&self, wanted: &[u8]) -> bool {
        let command = &self.command[..self.command_len];
        process_name::matches(command, wanted)
    }
}

fn pid_info(pid: u32) -> Option<ProcessInfo> {
    let mut words = [0u64; INFO_WORDS];
    // SAFETY: PROC_PID_INFO takes a scalar pid and a live 41-word array owned by this
    // caller; the kernel validates the pid and writes the identity plus the command name.
    let raw = unsafe {
        syscall3(
            PROC_PID_INFO,
            pid as usize,
            words.as_mut_ptr() as usize,
            words.len(),
        )
    };
    Errno::from_ret(raw).ok()?;
    let mut command = [0u8; 128];
    let mut command_len = 0usize;
    for word in &words[COMMAND_WORD..] {
        for byte in word.to_le_bytes() {
            if byte == 0 {
                return Some(ProcessInfo {
                    ppid: u32::try_from(words[1]).ok()?,
                    command,
                    command_len,
                });
            }
            if let Some(slot) = command.get_mut(command_len) {
                *slot = byte;
                command_len += 1;
            }
        }
    }
    Some(ProcessInfo {
        ppid: u32::try_from(words[1]).ok()?,
        command,
        command_len,
    })
}

fn self_pid() -> u32 {
    let mut words = [0u64; 8];
    // SAFETY: PROC_SELF_INFO writes eight words into the live caller-owned array.
    let raw = unsafe { syscall3(PROC_SELF_INFO, words.as_mut_ptr() as usize, words.len(), 0) };
    if Errno::from_ret(raw).is_err() {
        return 0;
    }
    u32::try_from(words[0]).unwrap_or(0)
}

fn chain_relevant(record: &Record) -> bool {
    matches!(
        syscall_name(record.syscall),
        "read"
            | "write"
            | "open"
            | "close"
            | "call"
            | "recv"
            | "send"
            | "debug_read"
            | "debug_write"
            | "nanosleep"
            | "futex"
            | "proc_create"
            | "proc_set_command"
            | "thread_create"
            | "proc_wait"
            | "exit"
    )
}

fn find_login_parent() -> Option<u32> {
    for pid in 1..=SCAN_MAX {
        let Some(info) = pid_info(pid) else {
            continue;
        };
        // The prepared manifest names getty before it starts. Retarget while
        // it is still waiting for the username, not after losing early spawn
        // records in the broad PID-1 service stream.
        if info.ppid == 1 && info.command_is(b"getty") {
            return Some(pid);
        }
        if info.command_is(b"login") || info.command_is(b"brush") {
            return (info.ppid != 0).then_some(info.ppid);
        }
    }
    None
}

fn find_brush(parent: u32) -> Option<u32> {
    (1..=SCAN_MAX).find(|&pid| {
        pid_info(pid).is_some_and(|info| info.ppid == parent && info.command_is(b"brush"))
    })
}

struct BufferState {
    slots: [Record; BUFFER_RECORDS],
    head: usize,
    count: usize,
}

struct Buffer(core::cell::UnsafeCell<BufferState>);

// SAFETY: the collector is a single-threaded process; only `buffer_push` and
// `buffer_flush` access the state, and they never run concurrently.
unsafe impl Sync for Buffer {}

static BUFFER: Buffer = Buffer(core::cell::UnsafeCell::new(BufferState {
    slots: [Record::EMPTY; BUFFER_RECORDS],
    head: 0,
    count: 0,
}));

fn buffer_push(record: &Record) {
    // SAFETY: single-threaded access to the static ring; the invariant is on `Buffer`.
    let state = unsafe { &mut *BUFFER.0.get() };
    state.slots[state.head] = *record;
    state.head = (state.head + 1) % BUFFER_RECORDS;
    if state.count < BUFFER_RECORDS {
        state.count += 1;
    }
}

struct Tally {
    entries: u32,
    returns: u32,
    errors: u32,
    printed: u32,
}

fn buffer_find_tid(target: u32) -> u32 {
    // SAFETY: single-threaded access to the static ring; the invariant is on `Buffer`.
    let state = unsafe { &*BUFFER.0.get() };
    let start = (state.head + BUFFER_RECORDS - state.count) % BUFFER_RECORDS;
    for index in 0..state.count {
        let slot = (start + index) % BUFFER_RECORDS;
        let record = &state.slots[slot];
        if record.pid == target && record.tid != 0 {
            return record.tid;
        }
    }
    0
}

fn buffer_flush(target: u32) -> Tally {
    // SAFETY: single-threaded access to the static ring; the invariant is on `Buffer`.
    let state = unsafe { &mut *BUFFER.0.get() };
    let start = (state.head + BUFFER_RECORDS - state.count) % BUFFER_RECORDS;
    let mut tally = Tally {
        entries: 0,
        returns: 0,
        errors: 0,
        printed: 0,
    };
    for index in 0..state.count {
        let slot = (start + index) % BUFFER_RECORDS;
        let record = &state.slots[slot];
        if record.pid == target || record.ppid == target {
            count_record(record, &mut tally);
            print_record(record);
            tally.printed = tally.printed.saturating_add(1);
        }
    }
    state.head = 0;
    state.count = 0;
    tally
}

fn count_record(record: &Record, tally: &mut Tally) {
    if record.probe == SYSCALL_ENTRY_ID as u16 {
        tally.entries = tally.entries.saturating_add(1);
    } else if record.probe == SYSCALL_RETURN_ID as u16 {
        tally.returns = tally.returns.saturating_add(1);
        if record.arg1 != 0 {
            tally.errors = tally.errors.saturating_add(1);
        }
    }
}

fn now_ms() -> u64 {
    let Ok(ts) = clock_get(clock::MONOTONIC) else {
        return 0;
    };
    let seconds = u64::try_from(ts.tv_sec).unwrap_or(0);
    let nanos = u64::try_from(ts.tv_nsec).unwrap_or(0);
    seconds
        .saturating_mul(1000)
        .saturating_add(nanos / 1_000_000)
}

fn main(_args: raven_rt::Args) -> i32 {
    let consumer = Consumer::new(SyscallKernel);
    if consumer.clear().is_err() {
        println!("s804-collector: fail clear");
        return 1;
    }
    // PID 1 follow covers every service process (getty among them) until login appears.
    if consumer.set_target(Target::following(1, 0)).is_err() {
        println!("s804-collector: fail target");
        return 1;
    }
    if consumer.enable(SYSCALL_ENTRY_ID).is_err() || consumer.enable(SYSCALL_RETURN_ID).is_err() {
        println!("s804-collector: fail enable");
        return 1;
    }
    println!("s804-collector: armed target=1 follow=1 probes=1,2");

    let self_pid = self_pid();
    let deadline = now_ms().saturating_add(DEADLINE_MS);
    let mut buffer = [Record::default(); READ_BATCH];
    let mut getty = None;
    while now_ms() < deadline && getty.is_none() {
        match consumer.read(&mut buffer) {
            Ok(0) => {
                let _ = nanosleep(POLL_NS);
            }
            Ok(count) => {
                for record in buffer.iter().take(count) {
                    if record.ppid == 1
                        && record.pid != 1
                        && record.pid != self_pid
                        && chain_relevant(record)
                    {
                        buffer_push(record);
                    }
                }
            }
            Err(_) => {
                println!("s804-collector: fail read");
                break;
            }
        }
        if let Some(candidate) = find_login_parent()
            && buffer_find_tid(candidate) != 0
        {
            getty = Some(candidate);
        }
    }
    let Some(getty) = getty else {
        println!("s804-collector: fail no-login");
        return 1;
    };
    let getty_tid = buffer_find_tid(getty);
    if getty_tid == 0 {
        println!("s804-collector: fail no-getty-tid");
        return 1;
    }
    let mut tally = buffer_flush(getty);
    if consumer
        .set_target(Target::following(getty, getty_tid))
        .is_err()
    {
        println!("s804-collector: fail retarget");
        return 1;
    }
    println!("s804-collector: ready target={getty} tid={getty_tid} follow=1 probes=1,2");

    let mut records = tally.entries.saturating_add(tally.returns);
    let mut brush = None;
    let mut brush_read = false;
    loop {
        if now_ms() >= deadline {
            break;
        }
        if brush.is_none() {
            brush = find_brush(getty);
            if let Some(pid) = brush {
                println!("s804-collector: child pid={pid} ppid={getty} command=brush");
            }
        }
        match consumer.read(&mut buffer) {
            Ok(0) => {
                let _ = nanosleep(POLL_NS);
            }
            Ok(count) => {
                for record in buffer.iter().take(count) {
                    if record.pid != getty && record.ppid != getty {
                        continue;
                    }
                    records = records.saturating_add(1);
                    count_record(record, &mut tally);
                    if tally.printed < MAX_PRINT {
                        print_record(record);
                        tally.printed = tally.printed.saturating_add(1);
                        if !brush_read
                            && Some(record.pid) == brush
                            && record.ppid == getty
                            && record.probe == SYSCALL_ENTRY_ID as u16
                            && syscall_name(record.syscall) == "read"
                        {
                            println!(
                                "s804-collector: brush-read seq={} pid={} ppid={} tid={} handle={:#x}",
                                record.sequence, record.pid, record.ppid, record.tid, record.arg0,
                            );
                            brush_read = true;
                        }
                    }
                }
            }
            Err(_) => {
                println!("s804-collector: fail read");
                break;
            }
        }
    }

    let mut stats = [CpuStats::default(); 8];
    match consumer.stats(&mut stats) {
        Ok(count) => {
            for (cpu, entry) in stats.iter().take(count.min(stats.len())).enumerate() {
                println!(
                    "s804-collector: ring cpu={cpu} produced={} consumed={} dropped={} capacity={}",
                    entry.produced, entry.consumed, entry.dropped, entry.capacity
                );
            }
        }
        Err(_) => println!("s804-collector: fail stats"),
    }
    let _ = consumer.disable(SYSCALL_RETURN_ID);
    let _ = consumer.disable(SYSCALL_ENTRY_ID);
    let _ = consumer.set_target(Target::NONE);
    println!(
        "s804-collector: done target={getty} records={records} entries={} returns={} errors={} printed={}",
        tally.entries, tally.returns, tally.errors, tally.printed
    );
    0
}

fn print_record(record: &Record) {
    let name = syscall_name(record.syscall);
    if record.probe == SYSCALL_RETURN_ID as u16 {
        println!(
            "s804: R seq={} pid={} ppid={} tid={} cpu={} syscall={} name={} ret={} errno={}",
            record.sequence,
            record.pid,
            record.ppid,
            record.tid,
            record.cpu,
            record.syscall,
            name,
            record.arg0 as i64,
            record.arg1
        );
        return;
    }
    if record.probe != SYSCALL_ENTRY_ID as u16 {
        return;
    }
    println!(
        "s804: E seq={} pid={} ppid={} tid={} cpu={} syscall={} name={} args={:#x},{:#x},{:#x},{:#x} path={:?} path_flags={}",
        record.sequence,
        record.pid,
        record.ppid,
        record.tid,
        record.cpu,
        record.syscall,
        name,
        record.arg0,
        record.arg1,
        record.arg2,
        record.arg3,
        record.path_text(),
        record.path_flags
    );
}
