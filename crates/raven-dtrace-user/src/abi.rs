// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The S57 `DTRACE_*` syscall numbers and wire layouts.
//!
//! The wire records come from `raven-dtrace-core`, the source the kernel includes; using the same
//! type in the consumer removes any chance of a field-order drift between the two halves.

pub use raven_dtrace_core::Target;
pub use raven_dtrace_core::ring::{PATH_BYTES, PATH_FAULT, PATH_TRUNCATED, Record};
pub use raven_dtrace_core::syscall::{PathSource, name as syscall_name, path_source};

/// One listed probe.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProbeInfo {
    /// Stable probe identifier.
    pub id: u32,
    /// Provider name, NUL-padded.
    pub provider: [u8; 16],
    /// Probe name, NUL-padded.
    pub name: [u8; 32],
}

/// Per-CPU ring statistics.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuStats {
    /// Records accepted by the ring.
    pub produced: u64,
    /// Records handed to the consumer.
    pub consumed: u64,
    /// Records refused because the ring was full.
    pub dropped: u64,
    /// Ring capacity in records.
    pub capacity: u64,
}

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
/// `dtrace_target(pid: u32, tid: u32, flags: u32) -> 0`; zero pid/tid are wildcards, `(0, 0)`
/// clears the filter, and flag bit 0 follows the target's direct children. Requires root, like
/// every other state-changing control.
pub const TARGET: usize = 0x96;
/// `dtrace_target` flag: also match the target process's direct children.
pub const TARGET_FOLLOW: u32 = 1;

/// The `syscall:::entry` probe identifier.
pub const SYSCALL_ENTRY_ID: u32 = 1;
/// The `syscall:::return` probe identifier.
pub const SYSCALL_RETURN_ID: u32 = 2;

const _: () = assert!(core::mem::size_of::<Record>() == 136);
const _: () = assert!(core::mem::size_of::<ProbeInfo>() == 52);
const _: () = assert!(core::mem::size_of::<CpuStats>() == 32);

/// The provider name of a listed probe, or an empty string when it is not valid UTF-8.
#[must_use]
pub fn provider(info: &ProbeInfo) -> &str {
    text(&info.provider)
}

/// The probe name of a listed probe, or an empty string when it is not valid UTF-8.
#[must_use]
pub fn name(info: &ProbeInfo) -> &str {
    text(&info.name)
}

fn text(bytes: &[u8]) -> &str {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    core::str::from_utf8(bytes.get(..end).unwrap_or(&[])).unwrap_or("")
}

#[cfg(test)]
#[path = "abi_ut.rs"]
mod tests;
