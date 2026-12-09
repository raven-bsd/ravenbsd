// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! IOVA and frame retention across a VT-d invalidation.
//!
//! FreeBSD `sys/x86/iommu/iommu_utils.c` `iommu_qi_drain_tlb_flush` (BSD-2-Clause)
//! releases a map entry's address space only after `iommu_qi_seq_processed`
//! confirms the invalidation sequence completed. Raven has no hardware queue;
//! the same completion-before-reuse rule is a retention list drained by the next
//! globally completed invalidation.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::AtomicU64;

use raven_iommu::IovaAllocator;

/// Outcome of one global IOTLB invalidation request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalidation {
    /// The unit reported the flush complete.
    Complete,
    /// The bounded wait expired; the flush may still complete later.
    TimedOut,
    /// The unit reported a terminal invalidation failure.
    Failed,
}

impl Invalidation {
    /// Log text for the invalidation state.
    pub const fn text(self) -> &'static str {
        match self {
            Self::Complete => "IOTLB invalidation complete",
            Self::TimedOut => "IOTLB invalidation timed out",
            Self::Failed => "IOTLB invalidation failed",
        }
    }
}

/// One mapping whose device-visible revocation is not confirmed.
#[derive(Debug)]
pub struct Retained {
    /// Bus address reserved by the mapping.
    pub iova: u64,
    /// Mapping length in bytes.
    pub len: u64,
    /// Backing physical frames, in page order.
    pub frames: Vec<u64>,
    /// Process DMA quota charged by the mapping, released with it.
    pub quota: Option<Arc<AtomicU64>>,
}

/// What one revocation attempt released.
#[derive(Debug)]
pub enum Revoked {
    /// Every listed mapping may be freed now; their IOVAs are already released.
    Confirmed(Vec<Retained>),
    /// The IOVA and frames stay unavailable.
    Retained,
}

/// Holds revoked mappings until a global invalidation is confirmed.
pub struct Revocations {
    retained: Vec<Retained>,
    quarantined: Vec<Retained>,
}

impl Revocations {
    /// An empty retention list.
    pub const fn new() -> Self {
        Self {
            retained: Vec::new(),
            quarantined: Vec::new(),
        }
    }

    /// Number of mappings still retained or quarantined.
    pub fn retained(&self) -> usize {
        self.retained.len().saturating_add(self.quarantined.len())
    }

    /// Apply one invalidation outcome to a mapping that was just unmapped.
    ///
    /// Only `Complete` returns the IOVA to `allocator` and releases the frames;
    /// `TimedOut` and `Failed` keep both unavailable and quarantine the mapping.
    pub fn revoke(
        &mut self,
        allocator: &mut IovaAllocator,
        iova: u64,
        len: u64,
        frames: Vec<u64>,
        quota: Option<Arc<AtomicU64>>,
        outcome: Invalidation,
    ) -> Revoked {
        match outcome {
            Invalidation::Complete => {
                let mut released = self.confirm(allocator);
                let _ = allocator.release(iova, len);
                released.push(Retained {
                    iova,
                    len,
                    frames,
                    quota,
                });
                Revoked::Confirmed(released)
            }
            Invalidation::TimedOut | Invalidation::Failed => {
                self.retained.push(Retained {
                    iova,
                    len,
                    frames,
                    quota,
                });
                Revoked::Retained
            }
        }
    }

    /// Retain a mapping whose page-table removal failed.
    ///
    /// A later invalidation cannot confirm this mapping: the page-table entry
    /// may still be present, so the resources stay quarantined until it is
    /// repaired and explicitly released.
    pub fn retain(&mut self, iova: u64, len: u64, frames: Vec<u64>, quota: Option<Arc<AtomicU64>>) {
        self.quarantined.push(Retained {
            iova,
            len,
            frames,
            quota,
        });
    }

    /// Confirm every retained mapping; returns those released by this confirmation.
    pub fn confirm(&mut self, allocator: &mut IovaAllocator) -> Vec<Retained> {
        let released = core::mem::take(&mut self.retained);
        for entry in &released {
            let _ = allocator.release(entry.iova, entry.len);
        }
        released
    }
}

impl Default for Revocations {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "vtd_revocation_ut.rs"]
mod tests;
