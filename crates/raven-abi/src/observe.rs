// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Read-only process and system accounting snapshots.

/// `observe(selector, key, out, capacity) -> records_written`.
pub const OBSERVE: usize = 0x99;
/// Read strictly increasing nonzero `u32` PIDs greater than `key`.
pub const PID_LIST: usize = 0;
/// Read a [`ProcessStats`] for the PID in `key`.
pub const PROCESS_V1: usize = 1;
/// Read a [`SystemStats`]. The key must be zero.
pub const SYSTEM_V1: usize = 2;
/// Read per-CPU [`CpuStats`] records, starting at CPU index `key`.
pub const CPU_V1: usize = 3;
/// Read a process's [`IoStats`] for the PID in `key`.
pub const IO_V1: usize = 4;
/// `observe(NET_ACCOUNT, request, rx, tx)`: netd-only successful payload accounting.
pub const NET_ACCOUNT: usize = 5;
/// Read a blocked thread's native syscall number as a `u64` for the PID in `key`.
/// Returns [`NO_WAIT_SYSCALL`] when the sample has no attributable syscall.
pub const WAIT_V1: usize = 6;
/// A wait sample with no attributable native syscall.
pub const NO_WAIT_SYSCALL: u64 = u64::MAX;
/// Maximum PID records in one call.
pub const PID_BATCH: usize = 128;
/// Maximum CPU records returned by a single observation.
pub const CPU_BATCH: usize = 64;
/// Clock ticks per second in Linux-compatible procfs time fields.
pub const PROC_HZ: u64 = 100;

/// Resource counters for a PID, independent of legacy diagnostic words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct ProcessStats {
    /// State as an ASCII byte: `R`, `S`, `I` or `Z`.
    pub state: u64,
    /// Number of live threads.
    pub threads: u64,
    /// Nice adjustment.
    pub nice: i64,
    /// Monotonic time at process creation.
    pub start_ns: u64,
    /// Cumulative user CPU time.
    pub user_ns: u64,
    /// Cumulative system CPU time.
    pub system_ns: u64,
    /// Cumulative reaped-child user CPU time.
    pub child_user_ns: u64,
    /// Cumulative reaped-child system CPU time.
    pub child_system_ns: u64,
    /// Resident user memory, including shared mappings.
    pub resident_bytes: u64,
    /// User virtual address space occupied by mappings.
    pub virtual_bytes: u64,
    /// Minor page faults.
    pub minor_faults: u64,
    /// Major page faults.
    pub major_faults: u64,
    /// Minor page faults from reaped children.
    pub child_minor_faults: u64,
    /// Major page faults from reaped children.
    pub child_major_faults: u64,
    /// Voluntary context switches.
    pub voluntary_switches: u64,
    /// Involuntary context switches.
    pub involuntary_switches: u64,
    /// Foreground group of the controlling terminal; `-1` if none.
    pub foreground_group: i64,
}

/// System memory and clock values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct SystemStats {
    /// Monotonic nanoseconds since kernel time initialization.
    pub uptime_ns: u64,
    /// Wall-clock boot anchor in nanoseconds since the Unix epoch.
    pub boot_time_ns: u64,
    /// Total physical memory managed by the frame allocator.
    pub total_memory_bytes: u64,
    /// Free physical memory from the frame allocator.
    pub free_memory_bytes: u64,
    /// 1-, 5- and 15-minute averages of runnable threads, in hundredths.
    pub load_hundredths: [u64; 3],
    /// Latest runnable-thread count.
    pub runnable_threads: u64,
    /// Live non-idle threads, including sleeping threads.
    pub live_threads: u64,
    /// Most recently allocated process ID.
    pub last_pid: u64,
}

/// One core's cumulative timer-sampled CPU times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct CpuStats {
    /// Logical CPU index.
    pub index: u64,
    /// Time sampled in user mode.
    pub user_ns: u64,
    /// Time sampled executing kernel work.
    pub system_ns: u64,
    /// Time sampled in the scheduler's idle thread.
    pub idle_ns: u64,
}

/// Logical I/O counters, distinct from disk-block or interface-byte counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct IoStats {
    /// Bytes returned by successful read operations.
    pub read_bytes: u64,
    /// Bytes accepted by successful write operations.
    pub write_bytes: u64,
    /// Successful read operations.
    pub read_calls: u64,
    /// Successful write operations.
    pub write_calls: u64,
    /// TCP/UDP application payload received through netd.
    pub net_rx_bytes: u64,
    /// TCP/UDP application payload accepted by netd.
    pub net_tx_bytes: u64,
}

const _: () = assert!(core::mem::size_of::<ProcessStats>() == 17 * 8);
const _: () = assert!(core::mem::size_of::<SystemStats>() == 10 * 8);
const _: () = assert!(core::mem::size_of::<CpuStats>() == 4 * 8);
const _: () = assert!(core::mem::size_of::<IoStats>() == 6 * 8);
