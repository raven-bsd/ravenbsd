// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Native resource observation.

use crate::alloc_crate::vec::Vec;
use raven_abi::errno::Errno;
use raven_abi::observe::{
    CPU_BATCH, CPU_V1, CpuStats, IO_V1, IoStats, NET_ACCOUNT, OBSERVE, PID_BATCH, PID_LIST,
    PROCESS_V1, ProcessStats, SYSTEM_V1, SystemStats,
};

/// Enumerate the kernel PID registry using bounded pages.
pub fn pids() -> Result<Vec<u32>, Errno> {
    let mut list = Vec::new();
    let mut batch = [0u32; PID_BATCH];
    let mut after = 0;
    loop {
        // SAFETY: batch is a writable, aligned array of capacity PID_BATCH.
        let raw = unsafe {
            crate::sys::syscall4(
                OBSERVE,
                PID_LIST,
                after,
                batch.as_mut_ptr() as usize,
                batch.len(),
            )
        };
        let count = Errno::from_ret(raw)?;
        let page = batch.get(..count).ok_or(Errno::EPROTO)?;
        if let Some(&last) = page.last() {
            if last as usize <= after {
                return Err(Errno::EPROTO);
            }
            list.try_reserve(count).map_err(|_| Errno::ENOMEM)?;
            list.extend_from_slice(page);
            after = last as usize;
        }
        if count < PID_BATCH {
            return Ok(list);
        }
    }
}

/// Sample one process's counters.
pub fn process(pid: u32) -> Result<ProcessStats, Errno> {
    let mut stats = ProcessStats::default();
    // SAFETY: stats is a live writable record with the PROCESS_V1 layout.
    let raw = unsafe {
        crate::sys::syscall4(
            OBSERVE,
            PROCESS_V1,
            pid as usize,
            core::ptr::from_mut(&mut stats) as usize,
            1,
        )
    };
    Errno::from_ret(raw)?;
    Ok(stats)
}

/// Sample system memory and clock counters.
pub fn system() -> Result<SystemStats, Errno> {
    let mut stats = SystemStats::default();
    // SAFETY: stats is a live writable record with the SYSTEM_V1 layout.
    let raw = unsafe {
        crate::sys::syscall4(
            OBSERVE,
            SYSTEM_V1,
            0,
            core::ptr::from_mut(&mut stats) as usize,
            1,
        )
    };
    Errno::from_ret(raw)?;
    Ok(stats)
}

/// Read timer-sampled counters for all processors whose timers have started.
pub fn cpus() -> Result<Vec<CpuStats>, Errno> {
    let mut rows = [CpuStats::default(); CPU_BATCH];
    // SAFETY: rows is a writable array of CPU_BATCH CPU_V1 records.
    let raw =
        unsafe { crate::sys::syscall4(OBSERVE, CPU_V1, 0, rows.as_mut_ptr() as usize, rows.len()) };
    let count = Errno::from_ret(raw)?;
    Ok(rows.get(..count).ok_or(Errno::EPROTO)?.to_vec())
}

/// Read logical I/O counters for one process.
pub fn io(pid: u32) -> Result<IoStats, Errno> {
    let mut stats = IoStats::default();
    // SAFETY: stats is a live writable record with the IO_V1 layout.
    let raw = unsafe {
        crate::sys::syscall4(
            OBSERVE,
            IO_V1,
            pid as usize,
            core::ptr::from_mut(&mut stats) as usize,
            1,
        )
    };
    Errno::from_ret(raw)?;
    Ok(stats)
}

/// Record payload transferred by this server on a live TCP/UDP request.
pub fn net_account(request: raven_abi::types::Handle, rx: usize, tx: usize) -> Result<(), Errno> {
    if rx == 0 && tx == 0 {
        return Ok(());
    }
    // SAFETY: by-value scalars; the kernel validates request ownership and bounds.
    let raw = unsafe { crate::sys::syscall4(OBSERVE, NET_ACCOUNT, request.0 as usize, rx, tx) };
    Errno::from_ret(raw).map(|_| ())
}
