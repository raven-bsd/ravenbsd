// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `SYSINFO` (PG-21): CPU, memory and boot counters for `sysconf`/`sysinfo`.

use raven_abi::errno::Errno;
use raven_abi::sysinfo::SysInfo;
use raven_usercopy::UserSlice;

use crate::memory::frame;
use crate::sched::smp;
use crate::syscall::SyscallFrame;
use crate::time;
use crate::usercopy::copy_to_user;

/// `sysinfo(out: *mut SysInfo) -> 0`.
///
/// One record, filled from the live counters: the SMP bring-up state owns the CPU counts, the
/// frame allocator owns the page counts, and the RTC epoch owns the boot time. There is no CPU
/// hotplug, so the configured and online counts share the same source; they stay separate fields
/// so a later hotplug implementation can diverge them without changing the layout.
pub fn get(frame: &SyscallFrame) -> Result<usize, Errno> {
    let cpus = u32::try_from(smp::online_cpus()).unwrap_or(u32::MAX);
    let stats = frame::stats();
    let info = SysInfo {
        cpus_conf: cpus,
        cpus_online: cpus,
        mem_total_pages: stats
            .total_bytes
            .checked_div(raven_abi::PAGE_SIZE as u64)
            .unwrap_or(0),
        mem_free_pages: stats
            .free_bytes
            .checked_div(raven_abi::PAGE_SIZE as u64)
            .unwrap_or(0),
        boot_time_ns: time::boot_realtime_ns(),
    };
    let destination = UserSlice::new(
        frame.rdi,
        u64::try_from(core::mem::size_of::<SysInfo>()).map_err(|_| Errno::EFAULT)?,
    )?;
    // SAFETY: `info` is a live stack value and the slice covers exactly its bytes.
    let bytes = unsafe {
        core::slice::from_raw_parts(
            core::ptr::addr_of!(info).cast::<u8>(),
            core::mem::size_of::<SysInfo>(),
        )
    };
    copy_to_user(destination, bytes)?;
    Ok(0)
}
