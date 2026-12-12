// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! V1 admission, ownership and export over the existing native DTrace ring bank.

use super::model::{
    capture::{CaptureInfo, CaptureRecord},
    capture_gate::WriterGate,
    capture_session::{Error, Owner, Session, State, Target},
};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use raven_abi::errno::Errno;
use spin::{Mutex, MutexGuard};

pub(super) static CONTROL: Mutex<Session> = Mutex::new(Session::new());
pub(super) static GATE: WriterGate<64> = WriterGate::new();
static GATE_ID: AtomicU64 = AtomicU64::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static DEADLINE: AtomicU64 = AtomicU64::new(0);
static OWNER: AtomicU64 = AtomicU64::new(0);
static OWNER_INVALID: AtomicBool = AtomicBool::new(false);
static SELECT_PID: AtomicU64 = AtomicU64::new(0);
static SELECT_KIND: AtomicU8 = AtomicU8::new(0);
static FOLLOW: AtomicBool = AtomicBool::new(false);
static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static UNSUPPORTED: AtomicU64 = AtomicU64::new(0);
static COPY_LOST: AtomicU64 = AtomicU64::new(0);
static COVERAGE: AtomicU64 = AtomicU64::new(0);
static NODE_ID: AtomicU64 = AtomicU64::new(0);
static NEXT_CPU: Mutex<usize> = Mutex::new(0);

pub(crate) fn enabled() -> bool {
    GENERATION.load(Ordering::Relaxed) != 0
}

pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

pub(crate) fn is_owner(pid: u64) -> bool {
    OWNER.load(Ordering::Acquire) == pid
}

pub(crate) fn accepts(id: u64) -> bool {
    id != 0
        && id == generation()
        && GATE.token() != 0
        && !OWNER_INVALID.load(Ordering::Acquire)
        && crate::time::now_ns() <= DEADLINE.load(Ordering::Acquire)
}

fn missed(id: u64) {
    let expected = GATE.token();
    let _critical = crate::sync::critical();
    let Some(_writer) = GATE.admit(crate::sched::smp::percpu::this_cpu(), expected) else {
        return;
    };
    if generation() == id
        && id != 0
        && !OWNER_INVALID.load(Ordering::Acquire)
        && crate::time::now_ns() <= DEADLINE.load(Ordering::Acquire)
    {
        COVERAGE.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn node_id() -> u64 {
    match NODE_ID.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
        id.checked_add(1).filter(|id| *id <= i64::MAX as u64)
    }) {
        Ok(old) => old.saturating_add(1),
        Err(_) => {
            OWNER_INVALID.store(true, Ordering::Release);
            0
        }
    }
}

pub(super) fn fresh_gate() -> Result<u64, Errno> {
    GATE_ID
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_add(1))
        .map(|old| old.saturating_add(1))
        .map_err(|_| Errno::EAGAIN)
}

pub(super) fn quiesce() -> Result<(), Errno> {
    GATE.close();
    let start = crate::time::now_ns();
    while !GATE.quiescent() {
        if crate::time::now_ns().saturating_sub(start) >= 100_000_000 {
            return Err(Errno::EAGAIN);
        }
        core::hint::spin_loop();
    }
    Ok(())
}

fn error(error: Error) -> Errno {
    match error {
        Error::Busy => Errno::EBUSY,
        Error::Invalid => Errno::EINVAL,
        Error::Permission => Errno::EPERM,
        Error::Stale => Errno::ESRCH,
        Error::Exhausted | Error::Quiescing => Errno::EAGAIN,
    }
}

/// Reap abandoned live captures without holding controller locks across process lookup.
pub(crate) fn reap() -> Result<(), Errno> {
    let Some(current) = CONTROL.lock().current() else {
        return Ok(());
    };
    let Owner::Process(pid) = current.owner else {
        return Ok(());
    };
    let process = crate::process::lookup_pid(pid);
    let alive = process
        .as_ref()
        .is_some_and(|p| !p.exiting.load(Ordering::Acquire));
    let root = process.as_ref().is_some_and(|p| p.ids.lock().euid == 0);
    let now = crate::time::now_ns();
    let mut control = CONTROL.lock();
    if control.reclaimable(current.generation, now, alive, root) {
        stop(&mut control, current.generation)?;
        control.end(current.generation, true).map_err(error)?;
        reset_bank();
    }
    Ok(())
}

pub(crate) fn legacy_guard() -> Result<MutexGuard<'static, Session>, Errno> {
    reap()?;
    let control = CONTROL.lock();
    if control.current().is_some() {
        return Err(Errno::EBUSY);
    }
    Ok(control)
}

pub(crate) fn authorize(pid: u64, id: u64) -> Result<(), Errno> {
    CONTROL
        .lock()
        .authorize(pid, true, id)
        .map(|_| ())
        .map_err(error)
}

pub(crate) fn begin(owner: Owner, target: Target, duration_ms: u64) -> Result<u64, Errno> {
    reap()?;
    let mut control = CONTROL.lock();
    if control.current().is_some()
        || super::ENABLED.load(Ordering::Acquire) != 0
        || super::RINGS.iter().any(|ring| !ring.is_empty())
    {
        return Err(Errno::EBUSY);
    }
    quiesce()?;
    let gate = fresh_gate()?;
    let now = crate::time::now_ns();
    let id = control
        .begin(owner, target, now, duration_ms)
        .map_err(error)?;
    reset_bank();
    let record = control.current().ok_or(Errno::ESRCH)?;
    OWNER.store(
        match owner {
            Owner::Process(pid) => pid,
            Owner::Kernel => 0,
        },
        Ordering::Release,
    );
    OWNER_INVALID.store(false, Ordering::Release);
    let (kind, pid, follow) = match target {
        Target::Pid(pid, follow) => (1, pid, follow),
        Target::Service(_, pid) => (2, pid, false),
        Target::Boot => (3, 0, false),
    };
    SELECT_PID.store(pid, Ordering::Release);
    SELECT_KIND.store(kind, Ordering::Release);
    FOLLOW.store(follow, Ordering::Release);
    DEADLINE.store(record.deadline_ns, Ordering::Release);
    GENERATION.store(id, Ordering::Release);
    if !GATE.open(gate) {
        stop(&mut control, id)?;
        control.end(id, false).map_err(error)?;
        reset_bank();
        return Err(Errno::EAGAIN);
    }
    Ok(id)
}

fn reset_bank() {
    GENERATION.store(0, Ordering::Release);
    for ring in &super::RINGS {
        ring.reset();
    }
    ATTEMPTS.store(0, Ordering::Relaxed);
    UNSUPPORTED.store(0, Ordering::Relaxed);
    COPY_LOST.store(0, Ordering::Relaxed);
    COVERAGE.store(0, Ordering::Relaxed);
    *NEXT_CPU.lock() = 0;
}

fn stop(control: &mut Session, id: u64) -> Result<(), Errno> {
    control.close(id).map_err(error)?;
    quiesce()?;
    control.seal(id, crate::time::now_ns(), true).map_err(error)
}

pub(crate) fn seal(id: u64) -> Result<(), Errno> {
    stop(&mut CONTROL.lock(), id)
}

pub(crate) fn end(id: u64) -> Result<(), Errno> {
    let mut control = CONTROL.lock();
    if control
        .current()
        .is_some_and(|r| r.generation == id && r.export_in_progress)
    {
        return Err(Errno::EBUSY);
    }
    stop(&mut control, id)?;
    control.end(id, false).map_err(error)?;
    reset_bank();
    Ok(())
}

pub(crate) fn info(id: u64) -> Result<CaptureInfo, Errno> {
    let control = CONTROL.lock();
    let current = control
        .current()
        .filter(|r| r.generation == id)
        .ok_or(Errno::ESRCH)?;
    if current.export_in_progress {
        return Err(Errno::EBUSY);
    }
    if current.state == State::Closing {
        return Err(Errno::EAGAIN);
    }
    let mut info = CaptureInfo {
        state: if current.state == State::Armed { 1 } else { 2 },
        generation: id,
        start_ns: current.start_ns,
        deadline_ns: current.deadline_ns,
        cut_ns: current.cut_ns.unwrap_or(0),
        sample_ns: crate::time::now_ns(),
        attempts: ATTEMPTS.load(Ordering::Acquire),
        unsupported_cpu: UNSUPPORTED.load(Ordering::Acquire),
        copy_lost: COPY_LOST.load(Ordering::Acquire),
        coverage_miss: COVERAGE.load(Ordering::Acquire),
        ..CaptureInfo::default()
    };
    for (row, ring) in info.cpus.iter_mut().zip(&super::RINGS) {
        let stats = ring.stats();
        row.pushed = stats.produced;
        row.popped = stats.consumed;
        row.dropped_full = stats.dropped;
        info.pending = info
            .pending
            .saturating_add(stats.produced.saturating_sub(stats.consumed));
    }
    Ok(info)
}

/// Pop a bounded batch under control serialization. Caller allocated the output before entry.
pub(crate) fn read(
    id: u64,
    max: usize,
    out: &mut alloc::vec::Vec<CaptureRecord>,
) -> Result<(), Errno> {
    let mut control = CONTROL.lock();
    control.start_export(id).map_err(error)?;
    let mut cursor = NEXT_CPU.lock();
    let mut empty = 0;
    while out.len() < max && empty < super::MAX_DTRACE_CPUS {
        let cpu = *cursor;
        *cursor = cpu
            .saturating_add(1)
            .checked_rem(super::MAX_DTRACE_CPUS)
            .unwrap_or(0);
        if let Some(slot) = super::RINGS.get(cpu).and_then(|ring| ring.pop()) {
            match CaptureRecord::unpack_slot(slot) {
                Some(record) => out.push(record),
                None => {
                    COPY_LOST.fetch_add(1, Ordering::Relaxed);
                }
            }
            empty = 0;
        } else {
            empty = empty.saturating_add(1);
        }
    }
    Ok(())
}

pub(crate) fn finish_read(id: u64, lost: usize) {
    let mut control = CONTROL.lock();
    if control.finish_export(id).is_ok() {
        COPY_LOST.fetch_add(lost as u64, Ordering::Relaxed);
    }
}

/// Publish without allocation, process lookup, event notification, or a scheduler lock.
pub(crate) fn emit(id: u64, mut record: CaptureRecord) {
    if id == 0 || !enabled() {
        return;
    }
    let expected = GATE.token();
    let _critical = crate::sync::critical();
    let cpu = crate::sched::smp::percpu::this_cpu();
    let Some(_writer) = GATE.admit(cpu, expected) else {
        return;
    };
    if generation() != id || OWNER_INVALID.load(Ordering::Acquire) {
        return;
    }
    let now = crate::time::now_ns();
    if now > DEADLINE.load(Ordering::Acquire) {
        return;
    }
    let Ok(seq) = ATTEMPTS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
    else {
        OWNER_INVALID.store(true, Ordering::Release);
        return;
    };
    record.seq = seq.saturating_add(1);
    record.ns = now;
    if let Some(ring) = super::RINGS.get(cpu) {
        record.cpu = cpu as u16;
        ring.push(record.pack_slot());
    } else {
        UNSUPPORTED.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn process_exit(pid: u64) {
    if OWNER.load(Ordering::Acquire) == pid {
        OWNER_INVALID.store(true, Ordering::Release);
    }
}

pub(crate) fn selected(process: &crate::process::Process) -> bool {
    if !enabled() || process.id == OWNER.load(Ordering::Relaxed) {
        return false;
    }
    let id = generation();
    let kind = SELECT_KIND.load(Ordering::Acquire);
    if kind == 3 {
        return false;
    }
    let pid = SELECT_PID.load(Ordering::Acquire);
    if process.id == pid {
        return true;
    }
    if kind == 1 && FOLLOW.load(Ordering::Acquire) {
        if let Some(ids) = process.ids.try_lock() {
            return ids.ppid == pid;
        }
        missed(id);
    }
    false
}

pub(crate) fn seed_request(server: &crate::process::Process) -> bool {
    match SELECT_KIND.load(Ordering::Acquire) {
        2 => server.id == SELECT_PID.load(Ordering::Acquire),
        3 => matches!(super::context::role(server), 1..=4),
        _ => false,
    }
}

pub(crate) fn boot_mode() -> bool {
    enabled() && SELECT_KIND.load(Ordering::Acquire) == 3
}
