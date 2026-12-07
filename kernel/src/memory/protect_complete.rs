// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Public result of the deferred `protect` TLB shootdown.
//!
//! `protect` applies the page-table and VMA change under the address-space mutex and then issues
//! [`crate::sched::smp::shootdown::flush_range`] after the mutex is dropped. On aarch64 the flush
//! reports `false` when a remote CPU cannot take the SGI or does not acknowledge inside the hold
//! bound, so the cross-CPU completion is not confirmed. The public syscall result must agree with
//! that completion and must never report success for an unconfirmed shootdown.
//!
//! The page tables and the VMA tree already carry the new protection when the flush fails.
//! Undoing them would need a second shootdown that can fail the same way, so the change is not
//! rolled back: the caller gets a retryable error and may repeat `protect`, which reapplies the
//! same protection and publishes a fresh flush.

use raven_abi::errno::Errno;

/// The public result of a `protect` whose shootdown completion is `completed`.
///
/// `EAGAIN` is the retryable failure: the protection change is already applied locally, but the
/// caller is told the cross-CPU invalidation is unconfirmed so it never treats the mapping as
/// fully protected. Repeating `protect` reapplies the same protection and publishes a new flush.
pub fn protect_result(completed: bool) -> Result<(), Errno> {
    if completed {
        Ok(())
    } else {
        Err(Errno::EAGAIN)
    }
}

#[cfg(test)]
#[path = "protect_complete_ut.rs"]
mod tests;
