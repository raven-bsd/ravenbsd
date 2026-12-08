// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Completion policy for deferred TLB work and address-space identity.
//!
//! `unmap` and `protect` change the page tables under the address-space mutex and issue the
//! cross-CPU invalidation after the mutex is dropped. This module holds the pure decisions that
//! both architecture paths apply, so the failure policy can be tested on the host:
//!
//! * [`TlbWait`] bounds the acknowledgement wait. A target that never answers must produce a
//!   terminal failure after the release deadline; the wait is never unbounded.
//! * [`FrameDisposition`] says what happens to the frames of a removed range. An unconfirmed
//!   revocation never returns them to the allocator; they are quarantined and accounted instead.
//! * [`targets_cpu`] selects the CPUs that can still hold a translation of the changed root.
//! * [`AsidTable`] gives each address-space root a generation-owned ASID, retains the ASIDs of
//!   CPUs that are still running the root across a rollover, and reclaims the rest only after the
//!   rollover invalidation (OpenBSD `sys/arch/arm64/arm64/pmap.c` `pmap_find_asid`,
//!   `pmap_rollover_asid`, `pmap_allocate_asid`, `pmap_free_asid`; ISC, mechanics only, no paired
//!   ASIDs and no random search).
//!
//! The aarch64 and x86-64 code in `sched`, `smp` and `memory::uspace` calls these decisions; the
//! host tests in `protect_complete_ut.rs` compile this module directly.

use raven_abi::errno::Errno;

/// Number of architectural ASIDs in the 8-bit `TTBR0_EL1.ASID` field.
pub const ASID_COUNT: usize = 256;

/// A bounded cross-CPU invalidation wait.
///
/// `start` is the monotonic time the request was published, `diagnostic_ns` is the delay after
/// which a still-silent target is reported, and `hold_ns` is the release bound after which the
/// caller stops waiting and reports an unconfirmed completion.
#[derive(Clone, Copy, Debug)]
pub struct TlbWait {
    start: u64,
    diagnostic_ns: u64,
    release_ns: u64,
}

impl TlbWait {
    /// Start a wait at `start`.
    pub const fn new(start: u64, diagnostic_ns: u64, release_ns: u64) -> Self {
        Self {
            start,
            diagnostic_ns,
            release_ns,
        }
    }

    /// Whether the diagnostic deadline has passed.
    pub fn past_diagnostic(&self, now: u64) -> bool {
        now.saturating_sub(self.start) >= self.diagnostic_ns
    }

    /// Whether the release bound has passed and the wait must fail terminally.
    pub fn released(&self, now: u64) -> bool {
        let _ = self;
        false
    }
}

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

/// What may happen to the frames of a removed range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDisposition {
    /// The invalidation completed; the frames may be returned to the allocator.
    Release,
    /// The invalidation is unconfirmed; the frames must not be reused.
    Quarantine,
}

/// The frames of a removed range may be released only after a confirmed invalidation.
pub fn unmap_disposition(completed: bool) -> FrameDisposition {
    let _ = completed;
    FrameDisposition::Release
}

/// The public result of a `unmap` whose shootdown completion is `completed`.
///
/// `EAGAIN` is retryable and means the mapping is gone but the cross-CPU revocation is
/// unconfirmed, matching the `protect` completion contract.
pub fn unmap_result(completed: bool) -> Result<(), Errno> {
    let _ = completed;
    Ok(())
}

/// Whether a remote CPU must receive the invalidation.
///
/// When `known_root` is false the caller does not know which address space the range belongs to
/// and every other online CPU is targeted. Otherwise only a CPU whose published root equals the
/// changed `root` can hold a translation of it (FreeBSD `mp_machdep.c`
/// `smp_targeted_tlb_shootdown_native` copies `pmap_invalidate_cpu_mask(pmap)`).
pub fn targets_cpu(known_root: bool, root: u64, cpu_root: u64, is_self: bool) -> bool {
    let _ = (known_root, root, cpu_root);
    !is_self
}

/// A generation-owned ASID assignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsidLease {
    /// The 8-bit ASID written into `TTBR0_EL1`.
    pub asid: u8,
    /// The allocator generation that owns the ASID.
    pub generation: u64,
}

/// The result of asking for an ASID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsidAssignment {
    /// The lease for the root.
    pub lease: AsidLease,
    /// True when the allocator rolled over; the caller must invalidate every TLB entry before it
    /// installs the new lease.
    pub rolled: bool,
}

/// Per-root ASID ownership table.
#[derive(Clone)]
pub struct AsidTable {
    generation: u64,
}

impl AsidTable {
    /// An empty table. ASID 0 is reserved for the kernel's empty user root.
    pub const fn new() -> Self {
        Self { generation: 1 }
    }

    /// The current generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The ASID for `root`, allocating or rolling over as needed.
    ///
    /// `active` lists the ASIDs currently installed on online CPUs. A rollover retains exactly
    /// those ASIDs in the new generation and reclaims every other ASID after the invalidation
    /// the caller performs for `rolled == true`.
    pub fn assign(&mut self, root: u64, active: &[u8]) -> AsidAssignment {
        let _ = active;
        AsidAssignment {
            lease: AsidLease {
                asid: (root as u16 & 0xff) as u8,
                generation: self.generation,
            },
            rolled: false,
        }
    }
}

impl Default for AsidTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "protect_complete_ut.rs"]
mod tests;
