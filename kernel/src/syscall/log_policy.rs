// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Authorization for the native system-log transport.

use raven_abi::errno::Errno;

/// Writers may append, PID 1 owns handoff, and root owns the system-log reader.
pub fn authorize(operation: u64, pid: u64, euid: u32) -> Result<(), Errno> {
    match operation {
        0 => Ok(()),
        1 if pid == 1 => Ok(()),
        1 => Err(Errno::EPERM),
        2 | 3 if euid == 0 => Ok(()),
        2 | 3 => Err(Errno::EACCES),
        _ => Err(Errno::EINVAL),
    }
}

#[cfg(test)]
#[path = "log_policy_ut.rs"]
mod tests;
