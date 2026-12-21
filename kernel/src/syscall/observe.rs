// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Read-only process list and accounting. Behaviour reference: FreeBSD
//! `sys/kern/kern_proc.c` (`sysctl_kern_proc`, `fill_kinfo_proc_only`).

use core::sync::atomic::Ordering;

use raven_abi::errno::Errno;
use raven_abi::observe::{
    CPU_BATCH, CPU_V1, CpuStats, IO_V1, IoStats, NET_ACCOUNT, NO_WAIT_SYSCALL, PID_BATCH, PID_LIST,
    PROCESS_V1, ProcessStats, SYSTEM_V1, SystemStats, WAIT_V1,
};
use raven_usercopy::UserSlice;

use super::SyscallFrame;
use crate::process::{self, ProcessState};
use crate::sched::thread::ThreadState;
use crate::usercopy::copy_to_user;

pub(super) fn get(frame: &SyscallFrame) -> Result<usize, Errno> {
    match frame.rdi as usize {
        PID_LIST if (1..=PID_BATCH as u64).contains(&frame.r10) => {
            let mut rows = [0u32; PID_BATCH];
            let after = u32::try_from(frame.rsi).map_err(|_| Errno::EINVAL)?;
            let slots = rows.get_mut(..frame.r10 as usize).ok_or(Errno::EINVAL)?;
            let count = process::list_pids_after(after, slots);
            if count != 0 {
                let mut wire = [0; PID_BATCH * size_of::<u32>()];
                let bytes = wire
                    .get_mut(..count.saturating_mul(size_of::<u32>()))
                    .ok_or(Errno::EOVERFLOW)?;
                for (field, pid) in bytes.chunks_exact_mut(4).zip(rows) {
                    field.copy_from_slice(&pid.to_le_bytes());
                }
                copy_to_user(UserSlice::new(frame.rdx, bytes.len() as u64)?, bytes)?;
            }
            Ok(count)
        }
        PROCESS_V1 if frame.r10 == 1 => {
            let target = process::lookup_pid(frame.rsi)
                .filter(|p| p.id != 0)
                .ok_or(Errno::ESRCH)?;
            let exec_audit = process::exec::resources::enabled()
                && process::current().is_some_and(|caller| caller.ids.lock().euid == 0);
            let ids = *target.ids.lock();
            let lifecycle = *target.state.lock();
            let state = match lifecycle {
                ProcessState::Created => b'I',
                ProcessState::Running if crate::sched::thread::process_runnable(target.id) => b'R',
                ProcessState::Running => b'S',
                ProcessState::Exited => b'Z',
            };
            let foreground_group = process::tty::session(ids.sid)
                .filter(|tty| !tty.is_hung())
                .map_or(-1, |tty| tty.fg_pgrp());
            let (virtual_bytes, resident_bytes) = {
                let mut address_space = target.address_space.lock();
                address_space.as_mut().map_or((0, 0), |space| {
                    if exec_audit {
                        space.trace_exec_residency(target.id);
                    }
                    (
                        space.virtual_bytes(),
                        space
                            .mapped_pages()
                            .saturating_mul(raven_abi::PAGE_SIZE as u64),
                    )
                })
            };
            if exec_audit {
                process::exec::resources::sample(&target);
            }
            let stats = ProcessStats {
                state: u64::from(state),
                threads: u64::from(target.threads.load(Ordering::Acquire)),
                nice: i64::from(target.nice()),
                start_ns: target.start_ns,
                user_ns: target.user_ns.load(Ordering::Acquire),
                system_ns: target.system_ns.load(Ordering::Acquire),
                child_user_ns: target.child_user_ns.load(Ordering::Acquire),
                child_system_ns: target.child_system_ns.load(Ordering::Acquire),
                virtual_bytes,
                resident_bytes,
                minor_faults: target.usage.minflt.load(Ordering::Acquire),
                major_faults: target.usage.majflt.load(Ordering::Acquire),
                child_minor_faults: target.usage.child_minflt.load(Ordering::Acquire),
                child_major_faults: target.usage.child_majflt.load(Ordering::Acquire),
                voluntary_switches: target.usage.nvcsw.load(Ordering::Acquire),
                involuntary_switches: target.usage.nivcsw.load(Ordering::Acquire),
                foreground_group,
            };
            // SAFETY: this live repr(C) record contains only initialized 64-bit fields, with
            // no padding per its wire size assertion.
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    core::ptr::from_ref(&stats).cast(),
                    size_of::<ProcessStats>(),
                )
            };
            copy_to_user(UserSlice::new(frame.rdx, bytes.len() as u64)?, bytes)?;
            Ok(1)
        }
        SYSTEM_V1 if frame.r10 == 1 && frame.rsi == 0 => {
            let memory = crate::memory::frame::stats();
            let stats = SystemStats {
                uptime_ns: crate::time::now_ns(),
                boot_time_ns: crate::time::boot_realtime_ns(),
                total_memory_bytes: memory.total_bytes,
                free_memory_bytes: memory.free_bytes,
                load_hundredths: crate::sched::observe::load(),
                runnable_threads: crate::sched::observe::runnable(),
                live_threads: crate::sched::thread::live_threads() as u64,
                last_pid: process::last_allocated_pid(),
            };
            // SAFETY: SystemStats contains only initialized u64 fields with no padding.
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    core::ptr::from_ref(&stats).cast(),
                    size_of::<SystemStats>(),
                )
            };
            copy_to_user(UserSlice::new(frame.rdx, bytes.len() as u64)?, bytes)?;
            Ok(1)
        }
        CPU_V1 if (1..=CPU_BATCH as u64).contains(&frame.r10) && frame.rsi <= CPU_BATCH as u64 => {
            let mut rows = [CpuStats::default(); CPU_BATCH];
            let limit = frame.r10 as usize;
            let cpus = (frame.rsi as usize..crate::sched::MAX_CPUS)
                .filter_map(crate::sched::observe::read);
            let count = rows
                .get_mut(..limit)
                .ok_or(Errno::EINVAL)?
                .iter_mut()
                .zip(cpus)
                .map(|(slot, cpu)| *slot = cpu)
                .count();
            if count != 0 {
                // SAFETY: count never exceeds the live, initialized rows; CpuStats has no padding.
                let bytes = unsafe {
                    core::slice::from_raw_parts(
                        rows.as_ptr().cast(),
                        count.saturating_mul(size_of::<CpuStats>()),
                    )
                };
                copy_to_user(UserSlice::new(frame.rdx, bytes.len() as u64)?, bytes)?;
            }
            Ok(count)
        }
        IO_V1 if frame.r10 == 1 => {
            let target = process::lookup_pid(frame.rsi)
                .filter(|p| p.id != 0)
                .ok_or(Errno::ESRCH)?;
            let [read_bytes, write_bytes, read_calls, write_calls] = target
                .usage
                .io
                .each_ref()
                .map(|count| count.load(Ordering::Relaxed));
            let [net_rx_bytes, net_tx_bytes] = target
                .usage
                .net
                .each_ref()
                .map(|count| count.load(Ordering::Relaxed));
            let stats = IoStats {
                read_bytes,
                write_bytes,
                read_calls,
                write_calls,
                net_rx_bytes,
                net_tx_bytes,
            };
            // SAFETY: IoStats is an initialized repr(C) record with no padding.
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    core::ptr::from_ref(&stats).cast(),
                    size_of::<IoStats>(),
                )
            };
            copy_to_user(UserSlice::new(frame.rdx, bytes.len() as u64)?, bytes)?;
            Ok(1)
        }
        WAIT_V1 if frame.r10 == 1 => {
            let target = process::lookup_pid(frame.rsi)
                .filter(|p| p.id != 0)
                .ok_or(Errno::ESRCH)?;
            let personality = target.personality.lock().personality;
            let syscall = if personality == raven_abi::types::Personality::Native {
                target
                    .threads_live
                    .lock()
                    .iter()
                    .filter_map(alloc::sync::Weak::upgrade)
                    .filter(|thread| thread.state() == ThreadState::Blocked)
                    .map(|thread| thread.observed_syscall.load(Ordering::Relaxed))
                    .find(|&number| number != NO_WAIT_SYSCALL)
                    .unwrap_or(NO_WAIT_SYSCALL)
            } else {
                NO_WAIT_SYSCALL
            };
            let bytes = syscall.to_le_bytes();
            copy_to_user(UserSlice::new(frame.rdx, bytes.len() as u64)?, &bytes)?;
            Ok(1)
        }
        NET_ACCOUNT => account_net(frame),
        _ => Err(Errno::EINVAL),
    }
}

/// The request capability identifies the actual caller, even on a passed or inherited socket.
/// Only the live `net` provider may report transfers, and only on a request it is serving.
fn account_net(frame: &SyscallFrame) -> Result<usize, Errno> {
    use crate::ipc::protocol::Opcode;
    use crate::process::handle::Object;
    use raven_abi::types::{Handle, Rights};

    let server = process::current().ok_or(Errno::ESRCH)?;
    let handle = Handle(u32::try_from(frame.rsi).map_err(|_| Errno::EBADF)?);
    let object = server.handles.lock().get(handle, Rights::WRITE).cloned()?;
    let Object::SchemeRequest(request) = object else {
        return Err(Errno::EBADF);
    };
    let provider = crate::ipc::registry::provider(&server, "net")?;
    if request.server.id != server.id
        || !request
            .file
            .as_ref()
            .is_some_and(|file| file.provider == provider)
    {
        return Err(Errno::EPERM);
    }
    let (rx, tx) = (frame.rdx, frame.r10);
    let (buffer_len, response_len) = request.capacities();
    let valid = match request.opcode {
        Opcode::Read => rx != 0 && tx == 0 && rx <= buffer_len,
        Opcode::Write => rx == 0 && tx != 0 && tx <= buffer_len,
        Opcode::Call => match (rx, tx) {
            (0, tx) => tx != 0 && tx <= buffer_len,
            (rx, 0) => rx != 0 && rx <= response_len,
            _ => false,
        },
        _ => false,
    };
    if !valid {
        return Err(Errno::EINVAL);
    }
    request.stage_net_payload([rx, tx])?;
    Ok(0)
}
