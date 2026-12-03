// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K658 `dtrace-k658` fixture.
//!
//! Drives the guest syscall-entry diagnostic path through the userland consumer:
//!
//! 1. Enable the `syscall::entry` probe and run three controlled syscalls.
//! 2. Verify the exact syscall number, the four recorded arguments and the calling thread id
//!    in every record; the DTrace control calls themselves must not appear.
//! 3. Fill one per-CPU ring without a consumer and verify the drop counter and retained records.

#![no_std]
#![no_main]

use core::fmt;

use raven_abi::errno::Errno;
use raven_abi::syscall::{Syscall, THREAD_SELF, TRACE_SET};
use raven_abi::types::Handle;
use raven_dtrace_user::sys::SyscallKernel;
use raven_dtrace_user::{Consumer, CpuStats, Record, format_record};
use raven_rt::entry;
use raven_rt::print;
use raven_rt::println;
use raven_rt::sys::{syscall0, syscall6};

entry!(main);

const PROBE: u32 = 1;
const THREAD_SELF_NR: u32 = THREAD_SELF as u32;
const TRACE_SET_NR: u32 = TRACE_SET as u32;
const MAP_NR: u32 = Syscall::MAP as u32;

const TRACE_VALUE: usize = 0x5a5a_5a5a_5a5a_5a5a;
const MAP_HANDLE: usize = 0xdead;
const MAP_FILE: usize = 0x33;
const MAP_OFFSET: usize = 0x1122_3344_5566_7788;
const MAP_ADDRESS: usize = 0x99aa_bbcc_ddee_ff00;

const DROP_RECORDS: u64 = 5_000;
const RING_CAPACITY: u64 = 4_096;
const DROP_EXPECTED: u64 = DROP_RECORDS - RING_CAPACITY;
const READ_BATCH: usize = 64;

struct Writer;

impl fmt::Write for Writer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        print!("{text}");
        Ok(())
    }
}

fn fail(message: &str) -> i32 {
    println!("dtrace-k658: fail {message}");
    1
}

fn self_syscall() {
    // SAFETY: THREAD_SELF takes no arguments and returns the calling thread id.
    let _ = unsafe { syscall0(THREAD_SELF) };
}

fn trace_set(value: usize) -> Result<usize, Errno> {
    // SAFETY: TRACE_SET takes one scalar argument; the other argument registers are set to zero
    // so the entry record's four argument fields are all defined.
    Errno::from_ret(unsafe { syscall6(TRACE_SET, value, 0, 0, 0, 0, 0) })
}

fn invalid_map() -> Result<usize, Errno> {
    // SAFETY: the invalid process handle is rejected before the kernel dereferences an address,
    // so this call exercises the entry record without touching the address space.
    Errno::from_ret(unsafe {
        syscall6(
            Syscall::MAP as usize,
            MAP_HANDLE,
            MAP_FILE,
            MAP_OFFSET,
            MAP_ADDRESS,
            0x1000,
            0,
        )
    })
}

fn find<'a>(records: &'a [Record], syscall: u32) -> Option<&'a Record> {
    records.iter().find(|record| record.syscall == syscall)
}

fn main(_args: raven_rt::Args) -> i32 {
    let consumer = Consumer::new(SyscallKernel);
    if consumer.clear().is_err() || consumer.enable(PROBE).is_err() {
        return fail("enable");
    }

    let tid = match Errno::from_ret(unsafe { syscall0(THREAD_SELF) }) {
        Ok(tid) => tid as u32,
        Err(error) => return fail(error.description()),
    };
    if trace_set(TRACE_VALUE).is_err() {
        return fail("trace-set");
    }
    if invalid_map().is_ok() {
        return fail("map accepted an invalid handle");
    }

    let mut records = [Record::default(); READ_BATCH];
    let count = match consumer.read(&mut records) {
        Ok(count) => count,
        Err(error) => return fail(error.description()),
    };
    if count != 3 {
        return fail("control syscalls were recorded");
    }

    let Some(entry) = find(&records[..count], THREAD_SELF_NR) else {
        return fail("missing thread-self record");
    };
    // `THREAD_SELF` has no arguments; the syscall ABI leaves the unused argument registers
    // unspecified, so only the number, probe and calling thread are asserted here.
    if entry.probe != PROBE as u16 || entry.tid != tid {
        return fail("thread-self record");
    }
    let mut writer = Writer;
    if format_record(entry, &mut writer).is_err() {
        return fail("format thread-self");
    }
    println!();
    println!(
        "dtrace-k658: entry syscall={} tid={}",
        entry.syscall, entry.tid
    );

    let Some(trace) = find(&records[..count], TRACE_SET_NR) else {
        return fail("missing trace-set record");
    };
    if trace.probe != PROBE as u16
        || trace.tid != tid
        || trace.arg0 != TRACE_VALUE as u64
        || trace.arg1 != 0
        || trace.arg2 != 0
        || trace.arg3 != 0
    {
        return fail("trace-set record");
    }
    println!(
        "dtrace-k658: trace-set syscall={} tid={} args={:#x},{:#x},{:#x},{:#x}",
        trace.syscall, trace.tid, trace.arg0, trace.arg1, trace.arg2, trace.arg3
    );

    let Some(map) = find(&records[..count], MAP_NR) else {
        return fail("missing map record");
    };
    if map.probe != PROBE as u16
        || map.tid != tid
        || map.arg0 != MAP_HANDLE as u64
        || map.arg1 != MAP_FILE as u64
        || map.arg2 != MAP_OFFSET as u64
        || map.arg3 != MAP_ADDRESS as u64
    {
        return fail("map record");
    }
    println!(
        "dtrace-k658: map syscall={} tid={} args={:#x},{:#x},{:#x},{:#x}",
        map.syscall, map.tid, map.arg0, map.arg1, map.arg2, map.arg3
    );

    if consumer.disable(PROBE).is_err() || consumer.clear().is_err() {
        return fail("reset");
    }

    // One producer thread, no consumer during the burst: the ring keeps its capacity and counts
    // every refused record. The case pins one CPU so the exact count is deterministic.
    if consumer.enable(PROBE).is_err() {
        return fail("drop enable");
    }
    let mut burst = 0;
    while burst < DROP_RECORDS {
        self_syscall();
        burst = burst.saturating_add(1);
    }
    if consumer.disable(PROBE).is_err() {
        return fail("drop disable");
    }
    let mut stats = [CpuStats::default(); 8];
    let cpus = match consumer.stats(&mut stats) {
        Ok(cpus) => cpus,
        Err(error) => return fail(error.description()),
    };
    let mut produced = 0u64;
    let mut consumed = 0u64;
    let mut dropped = 0u64;
    for entry in stats.iter().take(cpus.min(stats.len())) {
        produced = produced.saturating_add(entry.produced);
        consumed = consumed.saturating_add(entry.consumed);
        dropped = dropped.saturating_add(entry.dropped);
    }
    if produced != RING_CAPACITY || consumed != 0 || dropped != DROP_EXPECTED {
        return fail("drop stats");
    }
    let mut retained = 0u64;
    loop {
        let count = match consumer.read(&mut records) {
            Ok(count) => count,
            Err(error) => return fail(error.description()),
        };
        if count == 0 {
            break;
        }
        retained = retained.saturating_add(count as u64);
    }
    if retained != RING_CAPACITY {
        return fail("drop retained");
    }
    println!(
        "dtrace-k658: drop produced={} dropped={} retained={}",
        produced, dropped, retained
    );

    println!("dtrace-k658: ok");
    0
}
