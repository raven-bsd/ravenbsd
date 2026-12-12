// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! DTrace kernel provider: probe state, per-CPU rings and the syscall probes.
//!
//! The pure registry and ring model lives in `crates/raven-dtrace-core` and is included here with
//! the same `#[path]` pattern as `raven-evq-core`, so the host tests and the kernel use one
//! implementation. The provider is clean-room: the Illumos `sys/dtrace_impl.h` notes (per-CPU
//! buffers, ring wrap, per-buffer drop accounting) informed the design, and the separate entry and
//! return probe pair follows the Illumos `syscall` provider and the NetBSD `trace_enter`/
//! `trace_exit` record pair; no donor code was copied.

pub(crate) mod boot;
pub(crate) mod capture;
pub(crate) mod context;
#[path = "../../../crates/raven-dtrace-core/src/model.rs"]
#[allow(dead_code)]
// Shared host codec exposes decoders and variants unused by this kernel adapter.
pub(crate) mod model;

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use raven_abi::errno::Errno;
use raven_usercopy::UserSlice;
use spin::Mutex;

use crate::event::UserEvent;
use crate::syscall::SyscallFrame;
use crate::syscall::dtrace::is_control;
use crate::usercopy::copy_from_user;

/// Number of CPUs with a ring. Records produced on a higher CPU are counted as drops.
pub const MAX_DTRACE_CPUS: usize = 8;
/// Records per CPU ring.
pub const RING_CAPACITY: usize = 4096;

/// Bit of the syscall-entry probe in the enabled mask.
const SYSCALL_BIT: u64 = 1 << model::probe::SYSCALL_ENTRY_ID;
/// Bit of the syscall-return probe in the enabled mask.
const SYSCALL_RETURN_BIT: u64 = 1 << model::probe::SYSCALL_RETURN_ID;

/// Per-CPU rings. The producer is the owning CPU; the consumer is serialised by `CONSUMER`.
static RINGS: [model::Ring<RING_CAPACITY>; MAX_DTRACE_CPUS] =
    [const { model::Ring::new() }; MAX_DTRACE_CPUS];

/// Enabled probe mask.
static ENABLED: AtomicU64 = AtomicU64::new(0);
/// Event signalled when a ring transitions from empty to non-empty.
static WAKE_EVENT: Mutex<Option<Arc<UserEvent>>> = Mutex::new(None);
/// Serialises `DTRACE_READ` and `DTRACE_CLEAR`.
static CONSUMER: Mutex<()> = Mutex::new(());
/// Global record sequence number.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
/// Per-process/thread filter, packed by [`model::Target`]; zero traces everything.
static TARGET: AtomicU64 = AtomicU64::new(0);
/// True when the filter also matches the target's direct children.
static FOLLOW: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Bytes of an `execve` request header the path decoder reads (the base request is 88 bytes).
const EXEC_REQUEST_BYTES: usize = 88;
/// Byte offset of `path` in the `execve` request.
const EXEC_PATH_OFFSET: usize = 16;
/// Byte offset of `path_len` in the `execve` request.
const EXEC_PATH_LEN_OFFSET: usize = 24;

/// Fire the syscall-entry probe for a native syscall.
///
/// Called before dispatch. The check is one relaxed load when no consumer enabled the probe; the
/// control syscalls are excluded so a consumer cannot observe itself. When a target is installed,
/// only the target's records are written and only they pay for the path decode.
pub fn probe_syscall(frame: &SyscallFrame) {
    if ENABLED.load(Ordering::Relaxed) & SYSCALL_BIT == 0 {
        return;
    }
    let number = usize::try_from(frame.rax).unwrap_or(usize::MAX);
    if is_control(number) {
        return;
    }
    let expected = capture::GATE.token();
    let cpu = crate::sched::smp::percpu::this_cpu();
    if cpu >= MAX_DTRACE_CPUS {
        return;
    }
    let pid = crate::process::current().map_or(0, |process| process.id as u32);
    let tid = crate::sched::current_thread()
        .map(|thread| thread.tid)
        .unwrap_or(0);
    let ppid = parent_pid();
    if !target_matches(pid, tid, ppid) {
        return;
    }
    let mut record = model::Record {
        sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
        timestamp_ns: crate::time::now_ns(),
        arg0: frame.rdi,
        arg1: frame.rsi,
        arg2: frame.rdx,
        arg3: frame.r10,
        syscall: frame.rax as u32,
        tid,
        cpu: cpu as u16,
        probe: model::probe::SYSCALL_ENTRY_ID as u16,
        pid,
        ppid,
        ..model::Record::default()
    };
    decode_path(frame, &mut record);
    publish(expected, record);
}

/// Fire the syscall-return probe for a native syscall.
///
/// Called after dispatch with the result the caller will receive. The record carries the raw
/// return value in `arg0` and the errno in `arg1` (zero on success), so a consumer can pair it
/// with the entry record for the same thread and syscall. The control syscalls are excluded for
/// the same reason as on entry, and a call that never returns (process or thread exit) produces
/// no return record.
pub fn probe_syscall_return(frame: &SyscallFrame, result: &Result<usize, Errno>) {
    if ENABLED.load(Ordering::Relaxed) & SYSCALL_RETURN_BIT == 0 {
        return;
    }
    let number = usize::try_from(frame.rax).unwrap_or(usize::MAX);
    if is_control(number) {
        return;
    }
    let expected = capture::GATE.token();
    let cpu = crate::sched::smp::percpu::this_cpu();
    if cpu >= MAX_DTRACE_CPUS {
        return;
    }
    let pid = crate::process::current().map_or(0, |process| process.id as u32);
    let tid = crate::sched::current_thread()
        .map(|thread| thread.tid)
        .unwrap_or(0);
    let ppid = parent_pid();
    if !target_matches(pid, tid, ppid) {
        return;
    }
    let (value, errno) = match result {
        Ok(value) => (*value as u64, 0u64),
        Err(error) => (error.to_ret() as u64, u64::from(error.0)),
    };
    let record = model::Record {
        sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
        timestamp_ns: crate::time::now_ns(),
        arg0: value,
        arg1: errno,
        syscall: frame.rax as u32,
        tid,
        cpu: cpu as u16,
        probe: model::probe::SYSCALL_RETURN_ID as u16,
        pid,
        ppid,
        ..model::Record::default()
    };
    publish(expected, record);
}

/// The current process's parent id, or zero when the lock is contended.
///
/// A `try_lock` keeps the probe from ever spinning behind a process-lock holder; a missed parent
/// id only costs one followed record, never correctness of the target itself.
fn parent_pid() -> u32 {
    crate::process::current().map_or(0, |process| {
        process.ids.try_lock().map_or(0, |ids| ids.ppid as u32)
    })
}

/// True when `pid`/`tid` belong to the installed target (or no target is installed).
fn target_matches(pid: u32, tid: u32, ppid: u32) -> bool {
    let word = TARGET.load(Ordering::Relaxed);
    if word == 0 {
        return true;
    }
    let mut target = model::Target::decode(word);
    target.follow = FOLLOW.load(Ordering::Relaxed);
    target.matches_record(pid, tid, ppid)
}

/// Install or clear the per-process/thread filter. The caller validates a non-zero pid.
pub fn set_target(pid: u32, tid: u32, follow: bool) {
    TARGET.store(model::Target::new(pid, tid).encode(), Ordering::Release);
    FOLLOW.store(follow, Ordering::Release);
}

/// Clear the filter once its process is gone, so a recycled pid can never inherit it.
fn expire_target() {
    let word = TARGET.load(Ordering::Acquire);
    if word == 0 {
        return;
    }
    let target = model::Target::decode(word);
    if target.pid != 0 && crate::process::lookup_pid(u64::from(target.pid)).is_none() {
        TARGET.store(0, Ordering::Release);
        FOLLOW.store(false, Ordering::Release);
    }
}

/// Copy the first path argument of a path syscall into the record, fault-safely.
fn decode_path(frame: &SyscallFrame, record: &mut model::Record) {
    match model::syscall::path_source(record.syscall) {
        model::syscall::PathSource::Arg(index) => {
            let address = match index {
                0 => frame.rdi,
                1 => frame.rsi,
                2 => frame.rdx,
                3 => frame.r10,
                _ => return,
            };
            let (length, flags) = copy_user_path(address, &mut record.path);
            record.path_len = length;
            record.path_flags = flags;
        }
        model::syscall::PathSource::ExecRequest => {
            let (length, flags) = copy_exec_path(frame.rdi, &mut record.path);
            record.path_len = length;
            record.path_flags = flags;
        }
        model::syscall::PathSource::None => {}
    }
}

/// Copy a NUL-terminated user string, bounded by `out`. Truncation and faults are flagged, never
/// fatal, so a bad tracee pointer produces an empty field instead of a kernel panic.
fn copy_user_path(address: u64, out: &mut [u8]) -> (u8, u8) {
    if address == 0 || out.is_empty() {
        return (0, model::PATH_FAULT);
    }
    let mut index = 0usize;
    while index < out.len() {
        let Some(slot) = out.get_mut(index) else {
            break;
        };
        let Ok(offset) = u64::try_from(index) else {
            return (index as u8, model::PATH_FAULT);
        };
        let Ok(slice) = UserSlice::new(address.saturating_add(offset), 1) else {
            return (index as u8, model::PATH_FAULT);
        };
        if copy_from_user(core::slice::from_mut(slot), slice).is_err() {
            return (index as u8, model::PATH_FAULT);
        }
        if *slot == 0 {
            return (index as u8, 0);
        }
        index = index.saturating_add(1);
    }
    (out.len() as u8, model::PATH_TRUNCATED)
}

/// Copy the `path`/`path_len` pair out of an `execve` request, fault-safely.
fn copy_exec_path(request: u64, out: &mut [u8]) -> (u8, u8) {
    if request == 0 {
        return (0, model::PATH_FAULT);
    }
    let mut header = [0u8; EXEC_REQUEST_BYTES];
    let Ok(slice) = UserSlice::new(request, EXEC_REQUEST_BYTES as u64) else {
        return (0, model::PATH_FAULT);
    };
    if copy_from_user(&mut header, slice).is_err() {
        return (0, model::PATH_FAULT);
    }
    let Some(address) = read_word(&header, EXEC_PATH_OFFSET) else {
        return (0, model::PATH_FAULT);
    };
    let Some(length) = read_word(&header, EXEC_PATH_LEN_OFFSET) else {
        return (0, model::PATH_FAULT);
    };
    if address == 0 || length == 0 {
        return (0, 0);
    }
    copy_user_bytes(address, length, out)
}

/// Copy an exact user byte range of at most `length`, bounded by `out`.
fn copy_user_bytes(address: u64, length: u64, out: &mut [u8]) -> (u8, u8) {
    let wanted = usize::try_from(length).unwrap_or(usize::MAX);
    let take = wanted.min(out.len());
    for index in 0..take {
        let Some(slot) = out.get_mut(index) else {
            break;
        };
        let Ok(offset) = u64::try_from(index) else {
            return (index as u8, model::PATH_FAULT);
        };
        let Ok(slice) = UserSlice::new(address.saturating_add(offset), 1) else {
            return (index as u8, model::PATH_FAULT);
        };
        if copy_from_user(core::slice::from_mut(slot), slice).is_err() {
            return (index as u8, model::PATH_FAULT);
        }
    }
    if wanted > out.len() {
        (out.len() as u8, model::PATH_TRUNCATED)
    } else {
        (take as u8, 0)
    }
}

/// Read a little-endian `u64` from `bytes` at `offset`.
fn read_word(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice = bytes.get(offset..end)?;
    let mut word = [0u8; 8];
    word.copy_from_slice(slice);
    Some(u64::from_le_bytes(word))
}

/// Push a record into the CPU's ring and wake the consumer on an empty-to-non-empty transition.
fn publish(expected: u64, mut record: model::Record) {
    let _critical = crate::sync::critical();
    let cpu = crate::sched::smp::percpu::this_cpu();
    let Some(writer) = capture::GATE.admit(cpu, expected) else {
        return;
    };
    let Some(ring) = RINGS.get(cpu) else {
        return;
    };
    record.cpu = cpu as u16;
    let empty = ring.is_empty();
    let notify = ring.push(record) && empty;
    drop(writer);
    drop(_critical);
    if notify && capture::GATE.token() == expected {
        wake_consumer();
    }
}

/// Signal the consumer's event after records arrive.
fn wake_consumer() {
    let event = WAKE_EVENT.lock().as_ref().map(Arc::clone);
    if let Some(event) = event
        && event.signal()
    {
        crate::event::notify_event(&event);
    }
}

/// Enable a probe. `event` may be `None` when the consumer polls `DTRACE_READ`.
pub fn enable(id: u32, event: Option<Arc<UserEvent>>) -> Result<(), Errno> {
    let probe = model::probe(id).ok_or(Errno::EINVAL)?;
    let bit = 1u64
        .checked_shl(probe.id)
        .filter(|bit| *bit != 0)
        .ok_or(Errno::EINVAL)?;
    if let Some(event) = event {
        *WAKE_EVENT.lock() = Some(event);
    }
    if ENABLED.load(Ordering::Acquire) == 0 {
        capture::quiesce()?;
        if !capture::GATE.open(capture::fresh_gate()?) {
            return Err(Errno::EAGAIN);
        }
    }
    ENABLED.fetch_or(bit, Ordering::AcqRel);
    Ok(())
}

/// Disable a probe.
pub fn disable(id: u32) -> Result<(), Errno> {
    let probe = model::probe(id).ok_or(Errno::EINVAL)?;
    let bit = 1u64
        .checked_shl(probe.id)
        .filter(|bit| *bit != 0)
        .ok_or(Errno::EINVAL)?;
    ENABLED.fetch_and(!bit, Ordering::AcqRel);
    if ENABLED.load(Ordering::Acquire) == 0 {
        capture::quiesce()?;
        *WAKE_EVENT.lock() = None;
    }
    Ok(())
}

/// Drain up to `max` records round-robin across the online CPUs.
pub fn drain(max: usize, records: &mut alloc::vec::Vec<model::Record>) -> usize {
    if max == 0 {
        return 0;
    }
    expire_target();
    let _guard = CONSUMER.lock();
    let cpus = crate::sched::smp::online_cpus().min(MAX_DTRACE_CPUS);
    while records.len() < max {
        let mut progress = false;
        for ring in RINGS.iter().take(cpus) {
            if let Some(record) = ring.pop() {
                records.push(record);
                progress = true;
                if records.len() == max {
                    break;
                }
            }
        }
        if !progress {
            break;
        }
    }
    records.len()
}

/// Fill `out` with per-CPU statistics; returns the number of online CPUs represented.
pub fn stats(out: &mut [model::CpuStats]) -> usize {
    let cpus = crate::sched::smp::online_cpus().min(MAX_DTRACE_CPUS);
    let count = out.len().min(cpus);
    for (index, slot) in out.iter_mut().take(count).enumerate() {
        if let Some(ring) = RINGS.get(index) {
            *slot = ring.stats();
        }
    }
    count
}

/// Reset every ring; the caller must have disabled every probe.
pub fn clear() -> Result<(), Errno> {
    if ENABLED.load(Ordering::Acquire) != 0 {
        return Err(Errno::EBUSY);
    }
    let _guard = CONSUMER.lock();
    capture::quiesce()?;
    for ring in &RINGS {
        ring.reset();
    }
    SEQUENCE.store(0, Ordering::Release);
    TARGET.store(0, Ordering::Release);
    FOLLOW.store(false, Ordering::Release);
    *WAKE_EVENT.lock() = None;
    Ok(())
}

/// The static probe table.
pub fn probes() -> &'static [model::Probe] {
    model::PROBES
}

/// Fill one user-visible probe record.
pub fn probe_info(probe: &model::Probe) -> model::ProbeInfo {
    let mut info = model::ProbeInfo::default();
    model::probe::fill_info(probe, &mut info);
    info
}
