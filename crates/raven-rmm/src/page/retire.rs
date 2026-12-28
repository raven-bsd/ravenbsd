// SPDX-License-Identifier: MIT
// Copyright (c) 2017 Jeremy Soller
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Detached page-table frames and their ownership transition.
//!
//! A page-table frame starts attached to a live tree. Removing the last child unlinks the
//! empty table, but the frame is not reusable yet: a hardware page-table walker may still
//! depend on the old parent entry and any applicable translation invalidation has not completed.
//! The frame therefore enters [`DetachedTables`], the *detached but retained* state. Only an
//! architecture completion may consume that collection and make the frames reusable by the
//! physical allocator. A failed completion must quarantine the collection instead of freeing it.
//!
//! The collection is deliberately small and inline. A mapper operation never allocates
//! retirement metadata, and when the collection is full the mapper leaves any further empty
//! table attached to its parent instead of detaching an unrecorded frame. Leaving an empty
//! table attached is safe: it remains owned by the address space and is reclaimed by later
//! destruction after the root has been proven quiescent.

use crate::PhysAddr;

/// Maximum page-table frames retained by one mapping transaction.
///
/// A single 4 KiB unmap can detach at most three intermediate levels. A bounded range can
/// detach more; when this capacity is reached, further empty tables stay attached instead of
/// bypassing completion. The kernel can chain multiple transactions when it needs a larger
/// batch.
pub const DETACHED_TABLES_CAPACITY: usize = 16;

/// Page-table frames that have been unlinked from a live tree but are still owned by the
/// operation and may not be returned to the physical allocator yet.
///
/// This type is intentionally neither `Copy` nor `Clone`: ownership moves from the mapper to
/// the completion holder exactly once. It has no method that frees frames; the owning kernel
/// layer releases them only after the architecture completion succeeds.
#[derive(Debug)]
#[must_use = "detached page-table frames must be retained until completion"]
pub struct DetachedTables {
    frames: [PhysAddr; DETACHED_TABLES_CAPACITY],
    len: usize,
}

impl DetachedTables {
    /// An empty detachment set.
    pub const fn new() -> Self {
        Self {
            frames: [PhysAddr(0); DETACHED_TABLES_CAPACITY],
            len: 0,
        }
    }

    /// The fixed inline capacity.
    pub const fn capacity() -> usize {
        DETACHED_TABLES_CAPACITY
    }

    /// Number of detached table frames currently retained.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// True when no table frame is retained.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// True when the next detached frame would not fit.
    pub const fn is_full(&self) -> bool {
        self.len >= DETACHED_TABLES_CAPACITY
    }

    /// The retained frames in detachment order.
    pub fn as_slice(&self) -> &[PhysAddr] {
        self.frames.get(..self.len).unwrap_or(&[])
    }

    /// One retained frame.
    pub fn get(&self, index: usize) -> Option<PhysAddr> {
        if index >= self.len {
            return None;
        }
        self.frames.get(index).copied()
    }

    /// Retain one frame after the mapper has verified capacity and unlinked its parent entry.
    ///
    /// Returns false when the inline capacity is exhausted; the mapper then restores the
    /// parent entry so the frame stays attached and owned by the tree.
    pub(crate) fn push_within_capacity(&mut self, frame: PhysAddr) -> bool {
        let Some(slot) = self.frames.get_mut(self.len) else {
            return false;
        };
        *slot = frame;
        self.len = self.len.saturating_add(1);
        true
    }

    /// Forget the retained identities without freeing them.
    ///
    /// Used only by host-side tests that simulate an external completion. Production code
    /// moves the collection into the completion/quarantine layer instead.
    #[cfg(test)]
    pub fn forget_for_test(&mut self) {
        self.len = 0;
    }
}

impl Default for DetachedTables {
    fn default() -> Self {
        Self::new()
    }
}
