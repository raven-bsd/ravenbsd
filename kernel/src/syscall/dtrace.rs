// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `DTRACE_*` syscalls.
//!
//! The probe state and per-CPU rings live in `kernel/src/dtrace/`, included here as `provider` so
//! the syscall module owns the only wiring point in this file. Numbers are raw constants until the
//! reviewer assigns them in `raven-abi` (the ticket does not own the contract crate).

#[path = "../dtrace/mod.rs"]
mod provider;
pub(crate) use provider::boot::start as boot_capture;
pub(crate) use provider::context::{RequestTrace, ThreadTrace};
use provider::model::capture_abi;
pub(crate) use provider::{capture, context};

use alloc::sync::Arc;
use alloc::vec::Vec;

use raven_abi::errno::Errno;
use raven_abi::types::{Handle, Rights};
use raven_usercopy::UserSlice;

use crate::process;
use crate::process::handle::Object;
use crate::syscall::SyscallFrame;
use crate::usercopy::copy_to_user;

/// `dtrace_probe_list(out: *mut ProbeInfo, max: usize) -> count`.
pub const PROBE_LIST: usize = 0x90;
/// `dtrace_enable(probe: u32, flags: u32, event: Handle) -> 0`.
pub const ENABLE: usize = 0x91;
/// `dtrace_disable(probe: u32) -> 0`.
pub const DISABLE: usize = 0x92;
/// `dtrace_read(out: *mut Record, max: usize) -> count`.
pub const READ: usize = 0x93;
/// `dtrace_stats(out: *mut CpuStats, max: usize) -> cpus`.
pub const STATS: usize = 0x94;
/// `dtrace_clear() -> 0`.
pub const CLEAR: usize = 0x95;
/// `dtrace_target(pid: u32, tid: u32) -> 0`; zero fields are wildcards, `(0, 0)` clears the
/// filter. A non-zero pid must be live (`ESRCH` otherwise) and the state is left unchanged on
/// that error.
pub const TARGET: usize = 0x96;

/// Largest number of records one `DTRACE_READ` returns.
const MAX_READ_RECORDS: usize = 1024;

/// True for a DTrace control syscall. The syscall probe skips these.
#[must_use]
pub fn is_control(number: usize) -> bool {
    matches!(
        number,
        PROBE_LIST
            | ENABLE
            | DISABLE
            | READ
            | STATS
            | CLEAR
            | TARGET
            | capture_abi::CAPTURE
            | raven_abi::syscall::DTRACE_ENGINE_CONTROL
    )
}

/// Fire the syscall-entry probe. Called by the native dispatcher before decoding the call.
pub fn syscall_probe(frame: &SyscallFrame) {
    provider::probe_syscall(frame);
    context::syscall_enter(frame.rax as usize);
}

/// Fire the syscall-return probe with the result the caller will receive.
pub fn syscall_return_probe(frame: &SyscallFrame, result: &Result<usize, Errno>) {
    provider::probe_syscall_return(frame, result);
    if !is_control(frame.rax as usize) {
        context::syscall_return(frame.rax as usize, result);
    }
}

/// Dispatch one `DTRACE_*` control syscall.
///
/// Every state-changing control (`ENABLE`, `DISABLE`, `READ`, `STATS`, `CLEAR`) requires effective
/// uid 0 before the handler runs, so a denied caller cannot touch probe state or a ring. The
/// read-only `PROBE_LIST` stays available: it returns static probe ids/providers/names and never
/// a cross-process record. This mirrors the Illumos `dtrace_ioctl` `PRIV_DTRACE_*` gate.
pub fn dispatch(number: usize, frame: &SyscallFrame) -> Result<usize, Errno> {
    if number == capture_abi::CAPTURE {
        return dispatch_capture(frame);
    }
    if number != PROBE_LIST {
        super::basic::require_root()?;
    }
    let _capture_guard = if number != PROBE_LIST {
        Some(capture::legacy_guard()?)
    } else {
        None
    };
    match number {
        PROBE_LIST => probe_list(frame),
        ENABLE => enable(frame),
        DISABLE => disable(frame),
        READ => read(frame),
        STATS => stats(frame),
        CLEAR => clear(),
        TARGET => target(frame),
        _ => Err(Errno::ENOSYS),
    }
}

fn dispatch_capture(frame: &SyscallFrame) -> Result<usize, Errno> {
    use provider::model::{
        capture::{INFO_BYTES, RECORD_BYTES},
        capture_session::{Owner, Target},
    };
    let op = frame.rdi as usize;
    if op > capture_abi::BLOCK_MARK {
        return Err(Errno::EINVAL);
    }
    if op >= capture_abi::BIND {
        return context::dispatch_annotation(op, frame);
    }
    super::basic::require_root()?;
    let caller = process::current().ok_or(Errno::ESRCH)?;
    let id = frame.rsi;
    if op == capture_abi::BEGIN {
        if frame.rsi != 1 || frame.r9 & !1 != 0 {
            return Err(Errno::EINVAL);
        }
        let target = match frame.rdx {
            1 => {
                let process = process::lookup_pid(frame.r10).ok_or(Errno::ESRCH)?;
                if process.exiting.load(core::sync::atomic::Ordering::Acquire) {
                    return Err(Errno::ESRCH);
                }
                Target::Pid(process.id, frame.r9 != 0)
            }
            2 if frame.r9 == 0 => {
                let name = match frame.r10 {
                    1 => "file",
                    2 => "ufs",
                    3 => "block",
                    4 => "disk",
                    5 => "initfs",
                    _ => return Err(Errno::EINVAL),
                };
                let server = crate::ipc::registry::lookup(&caller, name)?;
                if server.ids.lock().euid != 0 {
                    return Err(Errno::EPERM);
                }
                Target::Service(frame.r10 as u8, server.id)
            }
            _ => return Err(Errno::EINVAL),
        };
        return capture::begin(Owner::Process(caller.id), target, frame.r8).map(|id| id as usize);
    }
    capture::authorize(caller.id, id)?;
    match op {
        capture_abi::INFO => {
            if frame.r10 != INFO_BYTES as u64 || frame.r8 != 0 || frame.r9 != 0 {
                return Err(Errno::EINVAL);
            }
            let destination = UserSlice::new(frame.rdx, INFO_BYTES as u64)?;
            let info = capture::info(id)?;
            copy_to_user(destination, &info.encode())?;
            Ok(0)
        }
        capture_abi::READ => {
            let count = usize::try_from(frame.r10).map_err(|_| Errno::EINVAL)?;
            if count > 64 || frame.r8 != RECORD_BYTES as u64 || frame.r9 != 0 {
                return Err(Errno::EINVAL);
            }
            if count == 0 {
                return Ok(0);
            }
            let length = count.checked_mul(RECORD_BYTES).ok_or(Errno::EINVAL)?;
            let destination = UserSlice::new(frame.rdx, length as u64)?;
            let mut records = Vec::new();
            records
                .try_reserve_exact(count)
                .map_err(|_| Errno::ENOMEM)?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(length).map_err(|_| Errno::ENOMEM)?;
            capture::read(id, count, &mut records)?;
            for record in &records {
                bytes.extend_from_slice(&record.encode());
            }
            let result = if bytes.is_empty() {
                Ok(())
            } else {
                copy_to_user(
                    UserSlice::new(destination.address(), bytes.len() as u64)?,
                    &bytes,
                )
            };
            capture::finish_read(id, if result.is_err() { records.len() } else { 0 });
            result?;
            Ok(records.len())
        }
        capture_abi::SEAL | capture_abi::END => {
            if frame.rdx | frame.r10 | frame.r8 | frame.r9 != 0 {
                return Err(Errno::EINVAL);
            }
            if op == capture_abi::SEAL {
                capture::seal(id)?
            } else {
                capture::end(id)?
            }
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

fn probe_list(frame: &SyscallFrame) -> Result<usize, Errno> {
    let out = frame.rdi;
    let max = usize::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    let probes = provider::probes();
    if max == 0 {
        return Ok(probes.len());
    }
    let count = max.min(probes.len());
    let bytes = count
        .checked_mul(core::mem::size_of::<provider::model::ProbeInfo>())
        .ok_or(Errno::EINVAL)?;
    if out == 0 {
        return Err(Errno::EFAULT);
    }
    let destination = UserSlice::new(out, bytes as u64)?;
    let mut infos = Vec::new();
    infos.try_reserve_exact(count).map_err(|_| Errno::ENOMEM)?;
    for probe in probes.iter().take(count) {
        infos.push(provider::probe_info(probe));
    }
    // SAFETY: `infos` holds `count` initialised records and the byte view covers exactly them.
    let source = unsafe { core::slice::from_raw_parts(infos.as_ptr().cast::<u8>(), bytes) };
    copy_to_user(destination, source)?;
    Ok(probes.len())
}

fn enable(frame: &SyscallFrame) -> Result<usize, Errno> {
    let probe = u32::try_from(frame.rdi).map_err(|_| Errno::EINVAL)?;
    let flags = u32::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    if flags != 0 {
        return Err(Errno::EINVAL);
    }
    let handle = Handle(u32::try_from(frame.rdx).map_err(|_| Errno::EBADF)?);
    let event = if handle == Handle::NONE {
        None
    } else {
        let caller = process::current().ok_or(Errno::ESRCH)?;
        let handles = caller.handles.lock();
        match handles.get(handle, Rights::SIGNAL) {
            Ok(Object::UserEvent(event)) => Some(Arc::clone(event)),
            Ok(_) => return Err(Errno::EBADF),
            Err(Errno::EACCES) => return Err(Errno::EPERM),
            Err(error) => return Err(error),
        }
    };
    provider::enable(probe, event)?;
    Ok(0)
}

fn disable(frame: &SyscallFrame) -> Result<usize, Errno> {
    let probe = u32::try_from(frame.rdi).map_err(|_| Errno::EINVAL)?;
    provider::disable(probe)?;
    Ok(0)
}

fn read(frame: &SyscallFrame) -> Result<usize, Errno> {
    let out = frame.rdi;
    let max = usize::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    if max == 0 {
        return Ok(0);
    }
    if max > MAX_READ_RECORDS {
        return Err(Errno::EINVAL);
    }
    let bytes = max
        .checked_mul(core::mem::size_of::<provider::model::Record>())
        .ok_or(Errno::EINVAL)?;
    let destination = UserSlice::new(out, bytes as u64)?;
    let mut records = Vec::new();
    records.try_reserve_exact(max).map_err(|_| Errno::ENOMEM)?;
    let count = provider::drain(max, &mut records);
    if count == 0 {
        return Ok(0);
    }
    let length = count
        .checked_mul(core::mem::size_of::<provider::model::Record>())
        .ok_or(Errno::EINVAL)?;
    // SAFETY: `records` holds `count` initialised records and the byte view covers exactly them.
    let source = unsafe { core::slice::from_raw_parts(records.as_ptr().cast::<u8>(), length) };
    copy_to_user(destination, source)?;
    Ok(count)
}

fn stats(frame: &SyscallFrame) -> Result<usize, Errno> {
    let out = frame.rdi;
    let max = usize::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    let cpus = crate::sched::smp::online_cpus().min(provider::MAX_DTRACE_CPUS);
    if max == 0 {
        return Ok(cpus);
    }
    let count = max.min(cpus);
    let bytes = count
        .checked_mul(core::mem::size_of::<provider::model::CpuStats>())
        .ok_or(Errno::EINVAL)?;
    if out == 0 {
        return Err(Errno::EFAULT);
    }
    let destination = UserSlice::new(out, bytes as u64)?;
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(count)
        .map_err(|_| Errno::ENOMEM)?;
    entries.resize(count, provider::model::CpuStats::default());
    let filled = provider::stats(&mut entries);
    let length = filled
        .checked_mul(core::mem::size_of::<provider::model::CpuStats>())
        .ok_or(Errno::EINVAL)?;
    // SAFETY: `entries[..filled]` is initialised and the byte view covers exactly it.
    let source = unsafe { core::slice::from_raw_parts(entries.as_ptr().cast::<u8>(), length) };
    copy_to_user(destination, source)?;
    Ok(cpus)
}

fn clear() -> Result<usize, Errno> {
    provider::clear()?;
    Ok(0)
}

fn target(frame: &SyscallFrame) -> Result<usize, Errno> {
    let pid = u32::try_from(frame.rdi).map_err(|_| Errno::EINVAL)?;
    let tid = u32::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
    let flags = u32::try_from(frame.rdx).map_err(|_| Errno::EINVAL)?;
    if flags & !1 != 0 {
        return Err(Errno::EINVAL);
    }
    if pid != 0 && process::lookup_pid(u64::from(pid)).is_none() {
        return Err(Errno::ESRCH);
    }
    provider::set_target(pid, tid, flags & 1 != 0);
    Ok(0)
}
