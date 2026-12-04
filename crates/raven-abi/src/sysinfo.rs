// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! System-information record returned by `SYSINFO` (PG-21).
//!
//! The kernel fills one [`SysInfo`] from its live counters: the online CPU count from the SMP
//! bring-up state, the frame allocator's managed/free bytes, and the RTC epoch at boot. The
//! layout is a user/kernel boundary and is frozen by the `const` assertions below.

/// CPU, memory and boot counters shared with user space.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SysInfo {
    /// CPUs configured at boot.
    pub cpus_conf: u32,
    /// CPUs currently online.
    pub cpus_online: u32,
    /// Total physical pages managed by the frame allocator.
    pub mem_total_pages: u64,
    /// Physical pages currently free (buddy plus per-CPU caches).
    pub mem_free_pages: u64,
    /// Boot time in nanoseconds since the Unix epoch.
    pub boot_time_ns: u64,
}

const _: () = assert!(core::mem::size_of::<SysInfo>() == 32);
const _: () = assert!(core::mem::align_of::<SysInfo>() == 8);
const _: () = assert!(core::mem::offset_of!(SysInfo, cpus_conf) == 0);
const _: () = assert!(core::mem::offset_of!(SysInfo, cpus_online) == 4);
const _: () = assert!(core::mem::offset_of!(SysInfo, mem_total_pages) == 8);
const _: () = assert!(core::mem::offset_of!(SysInfo, mem_free_pages) == 16);
const _: () = assert!(core::mem::offset_of!(SysInfo, boot_time_ns) == 24);

#[cfg(test)]
#[path = "sysinfo_ut.rs"]
mod tests;
