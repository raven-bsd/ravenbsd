// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S801 `dtrace-aarch64-ring` fixture.
//!
//! Proves the aarch64 `syscall` provider end to end without libc:
//!
//! 1. The static `syscall:::entry` (id 1) and `syscall:::return` (id 2) probes list.
//! 2. A `svc #0` call with sentinel arguments records `x8` as the syscall number and
//!    `x0..x3` in the entry argument words; the return record carries the value and errno.
//!    The read buffer itself is mapped by a six-argument `MAP`, so `x4` (length) and
//!    `x5` (flags) are exercised as well.
//! 3. The kernel-side pid/thread filter publishes only the selected child thread.
//! 4. A no-consumer burst overflows the per-CPU ring and the drop counter reports the loss.
//! 5. A short read buffer is rejected with `EFAULT` and an over-limit record count with
//!    `EINVAL`; the kernel keeps its finite bound.
//! 6. With effective uid 1000 the state-changing control is denied with `EPERM`, while the
//!    read-only probe list remains available.
//!
//! Any regression prints a `dtrace-aarch64: fail` line and exits nonzero.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};

use raven_abi::errno::Errno;
use raven_abi::syscall::THREAD_SELF;
use raven_abi::types::{Handle, clock, map, prot};
use raven_dtrace_user::Consumer;
use raven_dtrace_user::abi::{
    CpuStats, ENABLE, ProbeInfo, READ, Record, SYSCALL_ENTRY_ID, SYSCALL_RETURN_ID, Target, name,
    provider,
};
use raven_dtrace_user::sys::SyscallKernel;
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{clock_get, syscall0, syscall6, thread_create_ex, yield_now};

entry!(main);

/// Syscall number outside the native table: the dispatcher returns `ENOSYS`.
const UNKNOWN_SYSCALL: usize = 0x7fff;
/// The `ENOSYS` value the failing call reports.
const ENOSYS: u64 = Errno::ENOSYS.0 as u64;

/// `PROC_SELF_INFO`: `[pid, ppid, ...]` words.
const PROC_SELF_INFO: usize = 0x35;
/// `PROC_SETCRED_EX`: drop the effective uid for the root-gate check.
const PROC_SETCRED_EX: usize = 0x3B;
/// `setresuid` kind.
const KIND_SETRESUID: usize = 4;
/// The unprivileged uid the root gate drops to.
const UNPRIVILEGED_UID: usize = 1000;

const RING_CAPACITY: u64 = 4_096;
const BURST_RECORDS: u64 = 5_000;
const DROP_EXPECTED: u64 = BURST_RECORDS - RING_CAPACITY;
const CHILD_RECORDS: usize = 8;
const OVERHEAD_CALLS: usize = 1_000;

/// Argument sentinels carried in `x0..x3` of the traced call.
const ARG0: usize = 0xa1a1_a1a1;
const ARG1: usize = 0xb2b2_b2b2;
const ARG2: usize = 0xc3c3_c3c3;
const ARG3: usize = 0xd4d4_d4d4;

/// One page: too small for the `READ_MAX_SHORT` records the kernel is asked for.
const SHORT_BUF: usize = 0x7000_0000;
const SHORT_BUF_PAGES: usize = 1;
/// Records whose byte range (64 * 136 = 8,704) exceeds the single mapped page.
const READ_MAX_SHORT: usize = 64;
/// One past the kernel's finite `DTRACE_READ` bound.
const READ_MAX_OVERFLOW: usize = 1_025;

const STACK_SIZE: usize = 16 * 1024;

static CHILD_STACK: Stack = Stack(core::cell::UnsafeCell::new([0; STACK_SIZE]));
static CHILD_TID: AtomicU32 = AtomicU32::new(0);
/// Cleared by the kernel from `THREAD_EXIT`; `1` means "spawned", `0` means "exited".
static CHILD_CLEAR: AtomicU32 = AtomicU32::new(1);
static START: AtomicU32 = AtomicU32::new(0);

#[repr(align(16))]
struct Stack(core::cell::UnsafeCell<[u8; STACK_SIZE]>);

// SAFETY: the array is used as the child thread's initial user stack and is never accessed
// through a Rust reference while the thread runs.
unsafe impl Sync for Stack {}

core::arch::global_asm!(
    r#"
    .section .text
    .global dtrace_aarch64_thread_entry
    .type dtrace_aarch64_thread_entry, %function
dtrace_aarch64_thread_entry:
    bl dtrace_aarch64_thread_body
    sxtw x0, w0
    mov x8, #0x21
    svc #0
    brk #0
    .size dtrace_aarch64_thread_entry, . - dtrace_aarch64_thread_entry
"#
);

unsafe extern "C" {
    fn dtrace_aarch64_thread_entry();
}

fn checked(raw: isize) -> Result<usize, Errno> {
    Errno::from_ret(raw)
}

fn thread_self() -> Result<u32, &'static str> {
    // SAFETY: THREAD_SELF takes no arguments and returns the calling thread id.
    checked(unsafe { syscall0(THREAD_SELF) })
        .map(|tid| tid as u32)
        .map_err(|_| "thread-self")
}

fn map_fixed(address: usize, len: usize) -> Result<(), &'static str> {
    // SAFETY: scalar arguments; the kernel validates the fixed user range.
    checked(unsafe {
        syscall6(
            raven_abi::syscall::Syscall::MAP as usize,
            Handle::SELF_PROC.0 as usize,
            Handle::NONE.0 as usize,
            0,
            address,
            len,
            map::pack(prot::READ | prot::WRITE, map::FIXED),
        )
    })
    .map(|_| ())
    .map_err(|_| "map")
}

fn self_pid() -> Result<u32, &'static str> {
    let mut words = [0u64; 8];
    // SAFETY: `words` is a live eight-word output buffer; the kernel copies at most eight words.
    checked(unsafe {
        syscall6(
            PROC_SELF_INFO,
            words.as_mut_ptr() as usize,
            words.len(),
            0,
            0,
            0,
            0,
        )
    })
    .map_err(|_| "self-info")?;
    let pid = words[0];
    u32::try_from(pid).map_err(|_| "self-info pid")
}

fn drop_credentials() -> Result<(), &'static str> {
    // SAFETY: scalar arguments; the caller is privileged at this point and the kernel validates
    // the setresuid request.
    checked(unsafe {
        syscall6(
            PROC_SETCRED_EX,
            KIND_SETRESUID,
            UNPRIVILEGED_UID,
            UNPRIVILEGED_UID,
            UNPRIVILEGED_UID,
            0,
            0,
        )
    })
    .map(|_| ())
    .map_err(|_| "drop credentials")
}

/// The child thread: publish its tid, wait for the filter, then generate traced calls.
///
/// The thread entry stub calls this body and then issues `THREAD_EXIT`, so the exit entry
/// record is the last record the filter publishes for the child.
#[unsafe(no_mangle)]
pub extern "C" fn dtrace_aarch64_thread_body(_arg: usize) -> i32 {
    let Ok(tid) = thread_self() else {
        return 1;
    };
    CHILD_TID.store(tid, Ordering::Release);
    while START.load(Ordering::Acquire) == 0 {
        core::hint::spin_loop();
    }
    for _ in 0..CHILD_RECORDS {
        // SAFETY: THREAD_SELF takes no arguments.
        let _ = unsafe { syscall0(THREAD_SELF) };
    }
    0
}

fn stack_top() -> usize {
    let base = CHILD_STACK.0.get() as *const u8 as usize;
    base.saturating_add(STACK_SIZE)
}

fn spawn_child() -> Result<(), &'static str> {
    CHILD_TID.store(0, Ordering::Release);
    CHILD_CLEAR.store(1, Ordering::Release);
    START.store(0, Ordering::Release);
    thread_create_ex(
        Handle::SELF_PROC,
        dtrace_aarch64_thread_entry as *const () as usize,
        stack_top(),
        0,
        &CHILD_CLEAR as *const AtomicU32 as usize,
    )
    .map(|_| ())
    .map_err(|_| "child create")
}

fn wait_word(word: &AtomicU32, value: u32) -> Result<(), &'static str> {
    let mut spins = 0u32;
    while word.load(Ordering::Acquire) != value {
        yield_now();
        spins = spins.saturating_add(1);
        if spins > 4096 {
            return Err("child wait");
        }
    }
    Ok(())
}

fn read_all<F>(consumer: &Consumer<SyscallKernel>, mut visit: F) -> Result<usize, &'static str>
where
    F: FnMut(&Record) -> Result<(), &'static str>,
{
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

/// Phase 2: the recorded syscall number and argument words match the `svc #0` registers.
fn register_mapping(consumer: &Consumer<SyscallKernel>, main_tid: u32) -> Result<(), &'static str> {
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    consumer
        .enable(SYSCALL_RETURN_ID)
        .map_err(|_| "enable return")?;
    // SAFETY: THREAD_SELF ignores every argument; the sentinels exercise the register mapping.
    let returned = unsafe {
        syscall6(
            THREAD_SELF,
            ARG0,
            ARG1,
            ARG2,
            ARG3,
            0xe5e5_e5e5,
            0xf6f6_f6f6,
        )
    };
    let tid = checked(returned).map_err(|_| "thread-self")? as u32;
    // SAFETY: the number is outside the native table; the dispatcher returns `ENOSYS`.
    let _ = unsafe { syscall6(UNKNOWN_SYSCALL, 0, 0, 0, 0, 0, 0) };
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
    let (entry, entry_return, failed_entry, failed_return) =
        (records[0], records[1], records[2], records[3]);
    if entry.probe != SYSCALL_ENTRY_ID as u16
        || entry.syscall != THREAD_SELF as u32
        || entry.tid != main_tid
        || entry.arg0 != ARG0 as u64
        || entry.arg1 != ARG1 as u64
        || entry.arg2 != ARG2 as u64
        || entry.arg3 != ARG3 as u64
    {
        return Err("entry mapping");
    }
    if entry_return.probe != SYSCALL_RETURN_ID as u16
        || entry_return.syscall != THREAD_SELF as u32
        || entry_return.tid != main_tid
        || entry_return.arg0 != u64::from(tid)
        || entry_return.arg1 != 0
    {
        return Err("success return");
    }
    if failed_entry.probe != SYSCALL_ENTRY_ID as u16
        || failed_entry.syscall != UNKNOWN_SYSCALL as u32
    {
        return Err("failure entry");
    }
    if failed_return.probe != SYSCALL_RETURN_ID as u16
        || failed_return.syscall != UNKNOWN_SYSCALL as u32
        || failed_return.tid != main_tid
        || failed_return.arg0 != (-(ENOSYS as i64)) as u64
        || failed_return.arg1 != ENOSYS
    {
        return Err("failure return");
    }
    println!(
        "dtrace-aarch64: entry syscall={} x0={:#x} x1={:#x} x2={:#x} x3={:#x}",
        entry.syscall, entry.arg0, entry.arg1, entry.arg2, entry.arg3
    );
    println!(
        "dtrace-aarch64: return syscall={} tid={} ret={} errno={}",
        entry_return.syscall, entry_return.tid, entry_return.arg0, entry_return.arg1
    );
    Ok(())
}

/// Phase 3: the kernel-side filter publishes only the selected pid/tid.
fn target_filter(consumer: &Consumer<SyscallKernel>) -> Result<(), &'static str> {
    let pid = self_pid()?;
    spawn_child()?;
    let mut tid = 0u32;
    let mut spins = 0u32;
    while tid == 0 {
        tid = CHILD_TID.load(Ordering::Acquire);
        yield_now();
        spins = spins.saturating_add(1);
        if spins > 4096 {
            return Err("child tid");
        }
    }
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .set_target(Target::new(pid, tid))
        .map_err(|_| "target")?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    START.store(1, Ordering::Release);
    for _ in 0..4 {
        // SAFETY: THREAD_SELF ignores every argument; the calls come from the unfiltered tid.
        let _ = unsafe { syscall0(THREAD_SELF) };
    }
    wait_word(&CHILD_CLEAR, 0)?;
    consumer
        .disable(SYSCALL_ENTRY_ID)
        .map_err(|_| "disable entry")?;
    consumer
        .set_target(Target::NONE)
        .map_err(|_| "clear target")?;

    let count = read_all(consumer, |record| {
        if record.tid != tid {
            return Err("foreign thread");
        }
        if record.probe != SYSCALL_ENTRY_ID as u16 {
            return Err("foreign probe");
        }
        Ok(())
    })?;
    if count != CHILD_RECORDS + 1 {
        return Err("filtered count");
    }
    println!(
        "dtrace-aarch64: filter pid={} tid={} records={} main_excluded=1",
        pid, tid, count
    );
    Ok(())
}

/// Phase 4: a no-consumer burst overflows one ring and the loss stays visible.
fn ring_overflow(consumer: &Consumer<SyscallKernel>) -> Result<(), &'static str> {
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    let mut burst = 0u64;
    while burst < BURST_RECORDS {
        // SAFETY: THREAD_SELF takes no arguments.
        let _ = unsafe { syscall0(THREAD_SELF) };
        burst = burst.saturating_add(1);
    }
    consumer
        .disable(SYSCALL_ENTRY_ID)
        .map_err(|_| "disable entry")?;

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
    if produced != RING_CAPACITY || consumed != 0 || dropped != DROP_EXPECTED {
        return Err("drop counters");
    }
    let retained = read_all(consumer, |_record| Ok(()))?;
    if retained != RING_CAPACITY as usize {
        return Err("retained");
    }
    println!(
        "dtrace-aarch64: drop produced={} dropped={} retained={}",
        produced, dropped, retained
    );
    Ok(())
}

/// Phase 5: the finite read bound rejects a short buffer and an over-limit count.
fn read_bounds(consumer: &Consumer<SyscallKernel>) -> Result<(), &'static str> {
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    for _ in 0..READ_MAX_SHORT {
        // SAFETY: THREAD_SELF takes no arguments.
        let _ = unsafe { syscall0(THREAD_SELF) };
    }
    consumer
        .disable(SYSCALL_ENTRY_ID)
        .map_err(|_| "disable entry")?;

    // The one-page buffer holds 30 records; the 64 queued records make the copy fault.
    // SAFETY: the kernel validates the range; the mapped buffer is deliberately too short.
    let short = checked(unsafe { syscall6(READ, SHORT_BUF, READ_MAX_SHORT, 0, 0, 0, 0) });
    if short != Err(Errno::EFAULT) {
        return Err("short buffer accepted");
    }
    // The rejected copy may consume the queue; drain it and prove the ring still works.
    let mut records = [Record::default(); 8];
    let _ = read_all(consumer, |_record| Ok(()))?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    for _ in 0..4 {
        // SAFETY: THREAD_SELF takes no arguments.
        let _ = unsafe { syscall0(THREAD_SELF) };
    }
    consumer
        .disable(SYSCALL_ENTRY_ID)
        .map_err(|_| "disable entry")?;
    // SAFETY: the over-limit count is rejected before any user memory is touched.
    let overflow = checked(unsafe { syscall6(READ, SHORT_BUF, READ_MAX_OVERFLOW, 0, 0, 0, 0) });
    if overflow != Err(Errno::EINVAL) {
        return Err("overflow accepted");
    }
    let retained = consumer
        .read(&mut records)
        .map_err(|_| "read after bounds")?;
    if retained != 4 {
        return Err("ring drained by a rejected read");
    }
    println!(
        "dtrace-aarch64: bounds short={} overflow={} retained={}",
        Errno::EFAULT.0,
        Errno::EINVAL.0,
        retained
    );
    Ok(())
}

/// Phase 6: measure the syscall path with tracing off, enabled but filtered out, and on.
fn overhead(consumer: &Consumer<SyscallKernel>) -> Result<(), &'static str> {
    consumer.clear().map_err(|_| "clear")?;
    let off = measure(OVERHEAD_CALLS)?;
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .set_target(Target::new(0, u32::MAX))
        .map_err(|_| "target miss")?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    let miss = measure(OVERHEAD_CALLS)?;
    consumer
        .disable(SYSCALL_ENTRY_ID)
        .map_err(|_| "disable entry")?;
    consumer
        .set_target(Target::NONE)
        .map_err(|_| "clear target")?;
    consumer.clear().map_err(|_| "clear")?;
    consumer
        .enable(SYSCALL_ENTRY_ID)
        .map_err(|_| "enable entry")?;
    let on = measure(OVERHEAD_CALLS)?;
    consumer
        .disable(SYSCALL_ENTRY_ID)
        .map_err(|_| "disable entry")?;
    consumer.clear().map_err(|_| "clear")?;
    println!(
        "dtrace-aarch64: overhead calls={} off_ns={} miss_ns={} on_ns={}",
        OVERHEAD_CALLS, off, miss, on
    );
    Ok(())
}

fn now_ns() -> Result<u128, &'static str> {
    let timespec = clock_get(clock::MONOTONIC).map_err(|_| "clock")?;
    let seconds = u128::try_from(timespec.tv_sec).map_err(|_| "clock seconds")?;
    let nanos = u128::try_from(timespec.tv_nsec).map_err(|_| "clock nanos")?;
    Ok(seconds.saturating_mul(1_000_000_000).saturating_add(nanos))
}

fn measure(calls: usize) -> Result<u64, &'static str> {
    let start = now_ns()?;
    for _ in 0..calls {
        // SAFETY: THREAD_SELF takes no arguments.
        let _ = unsafe { syscall0(THREAD_SELF) };
    }
    let end = now_ns()?;
    Ok(u64::try_from(end.saturating_sub(start)).unwrap_or(u64::MAX))
}

/// Phase 7: an unprivileged caller is denied the state change but may list the probes.
fn root_gate() -> Result<(), &'static str> {
    drop_credentials()?;
    // SAFETY: scalar arguments; the caller is now unprivileged and the kernel enforces the gate.
    let enabled = checked(unsafe { syscall6(ENABLE, SYSCALL_ENTRY_ID as usize, 0, 0, 0, 0, 0) });
    if enabled != Err(Errno::EPERM) {
        return Err("root gate");
    }
    let mut probes = [ProbeInfo::default(); 8];
    let count = Consumer::new(SyscallKernel)
        .list_probes(&mut probes)
        .map_err(|_| "probe list after drop")?;
    if count != 2 {
        return Err("probe list count after drop");
    }
    println!(
        "dtrace-aarch64: root gate euid={} enable={} probe_list={}",
        UNPRIVILEGED_UID,
        Errno::EPERM.0,
        count
    );
    Ok(())
}

fn run() -> Result<(), &'static str> {
    let consumer = Consumer::new(SyscallKernel);
    let main_tid = thread_self()?;
    if map_fixed(SHORT_BUF, SHORT_BUF_PAGES * 4096).is_err() {
        return Err("map short buffer");
    }
    let mut probes = [ProbeInfo::default(); 8];
    let count = consumer
        .list_probes(&mut probes)
        .map_err(|_| "probe list")?;
    if count != 2 {
        return Err("probe count");
    }
    let entry_probe = probes.first().ok_or("probe slot")?;
    let return_probe = probes.get(1).ok_or("probe slot")?;
    if entry_probe.id != SYSCALL_ENTRY_ID
        || provider(entry_probe) != "syscall"
        || name(entry_probe) != "entry"
        || return_probe.id != SYSCALL_RETURN_ID
        || provider(return_probe) != "syscall"
        || name(return_probe) != "return"
    {
        return Err("probe info");
    }
    println!(
        "dtrace-aarch64: probes={} entry={}:{} return={}:{}",
        count,
        provider(entry_probe),
        name(entry_probe),
        provider(return_probe),
        name(return_probe)
    );

    register_mapping(&consumer, main_tid)?;
    target_filter(&consumer)?;
    ring_overflow(&consumer)?;
    read_bounds(&consumer)?;
    overhead(&consumer)?;
    root_gate()?;
    Ok(())
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("dtrace-aarch64: ok");
            0
        }
        Err(reason) => {
            println!("dtrace-aarch64: fail {}", reason);
            1
        }
    }
}
