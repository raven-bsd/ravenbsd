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
//! A detached collection is bound before the first pruning operation to the mapper's actual root,
//! an opaque incarnation identity, and a declared virtual range. The mapper rejects a foreign
//! root, a removal outside the bound range, or any push after the operation is sealed. The
//! collection records the exact removed coverage; completion scope is derived from that
//! coverage, not from a later caller-supplied label.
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
/// the completion holder exactly once. It has no method that frees frames or exposes copied
/// addresses as release authority; the owning kernel layer consumes it only through
/// [`DetachedTables::consume`] after validated completion authorization.
#[derive(Debug)]
#[must_use = "detached page-table frames must be retained until completion"]
pub struct DetachedTables {
    frames: [PhysAddr; DETACHED_TABLES_CAPACITY],
    len: usize,
    root: PhysAddr,
    identity: u64,
    scope_start: u64,
    scope_len: u64,
    removed_start: Option<u64>,
    removed_end: u64,
    bound: bool,
    sealed: bool,
    failed: bool,
}

impl DetachedTables {
    /// An unbound empty record used by the quarantine ledger to represent "no tables".
    ///
    /// It cannot accept mapper detachments until bound with [`Self::begin_removal`].
    pub const fn empty() -> Self {
        Self {
            frames: [PhysAddr(0); DETACHED_TABLES_CAPACITY],
            len: 0,
            root: PhysAddr(0),
            identity: 0,
            scope_start: 0,
            scope_len: 0,
            removed_start: None,
            removed_end: 0,
            bound: false,
            sealed: false,
            failed: false,
        }
    }

    /// Bind a new removal operation to the mapper root, retained incarnation identity and
    /// declared page-aligned range before any table can be pruned.
    pub fn begin_removal(root: PhysAddr, identity: u64, start: u64, len: u64) -> Option<Self> {
        let page = crate::PAGE_SIZE;
        let end = start.checked_add(len)?;
        if root.0 == 0
            || !root.0.is_multiple_of(page)
            || identity == 0
            || len == 0
            || !start.is_multiple_of(page)
            || !len.is_multiple_of(page)
        {
            return None;
        }
        Some(Self {
            frames: [PhysAddr(0); DETACHED_TABLES_CAPACITY],
            len: 0,
            root,
            identity,
            scope_start: start,
            scope_len: len,
            removed_start: None,
            removed_end: end,
            bound: true,
            sealed: false,
            failed: false,
        })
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

    /// True after a successful [`Self::begin_removal`] binding.
    pub const fn is_bound(&self) -> bool {
        self.bound
    }

    /// True after [`Self::seal`].
    pub const fn is_sealed(&self) -> bool {
        self.sealed
    }

    /// True after a removal operation failed after detaching a prefix.
    pub const fn is_failed(&self) -> bool {
        self.failed
    }

    /// Mark the removal terminal after a partial failure; failed collections cannot be sealed,
    /// extended, or consumed.
    pub(crate) fn mark_failed(&mut self) {
        if self.bound {
            self.failed = true;
            self.sealed = false;
        }
    }

    /// The bound root, when this collection is bound.
    pub const fn root(&self) -> Option<PhysAddr> {
        if self.bound { Some(self.root) } else { None }
    }

    /// The opaque bound incarnation identity, or zero for an unbound record.
    pub const fn identity(&self) -> u64 {
        self.identity
    }

    /// The declared removal range, when bound.
    pub const fn declared_range(&self) -> Option<(u64, u64)> {
        if self.bound {
            Some((self.scope_start, self.scope_len))
        } else {
            None
        }
    }

    /// The exact virtual range actually removed so far, when at least one leaf was removed.
    pub const fn removed_range(&self) -> Option<(u64, u64)> {
        match self.removed_start {
            Some(start) => {
                let end = if self.removed_end >= start {
                    self.removed_end
                } else {
                    start
                };
                Some((start, end.saturating_sub(start)))
            }
            None => None,
        }
    }

    /// The range a completion operation must invalidate.
    ///
    /// Once any removal was recorded this is the actual removed coverage (a conservative
    /// min..max span). A bound operation with no removed leaves uses its declared range; an
    /// unbound record has no completion scope.
    pub const fn completion_range(&self) -> Option<(u64, u64)> {
        if !self.bound {
            return None;
        }
        match self.removed_range() {
            Some(range) => Some(range),
            None => Some((self.scope_start, self.scope_len)),
        }
    }

    /// Diagnostic membership test; it does not grant release authority.
    pub fn contains_frame(&self, frame: PhysAddr) -> bool {
        self.frames
            .get(..self.len)
            .is_some_and(|frames| frames.contains(&frame))
    }

    /// Seal the removal before architectural completion. Once sealed, no further frames or
    /// coverage may be added to this operation.
    pub fn seal(&mut self) -> bool {
        if !self.bound || self.sealed || self.failed {
            return false;
        }
        if self.len != 0 && self.removed_start.is_none() {
            return false;
        }
        self.sealed = true;
        true
    }

    /// Consume a sealed collection and pass its retained frames once to `consumer`.
    ///
    /// Unsealed or failed collections expose no frame identities (`None`). This is the only way
    /// to obtain frame identities; consumption prevents rebinding of the same collection, and the
    /// kernel allocator boundary rejects copied addresses used without a validated release
    /// authority.
    pub fn consume<R>(self, consumer: impl FnOnce(&[PhysAddr]) -> R) -> Option<R> {
        if !self.sealed || self.failed {
            return None;
        }
        let slice = self.frames.get(..self.len).unwrap_or(&[]);
        Some(consumer(slice))
    }

    /// Whether this collection can accept a removal of `[start, start + len)` from `root` and the
    /// mapper's independent incarnation identity.
    pub(crate) fn accepts_removal(
        &self,
        root: PhysAddr,
        identity: u64,
        start: u64,
        len: u64,
    ) -> bool {
        if !self.bound
            || self.sealed
            || self.failed
            || root != self.root
            || identity == 0
            || identity != self.identity
            || len == 0
        {
            return false;
        }
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        let Some(scope_end) = self.scope_start.checked_add(self.scope_len) else {
            return false;
        };
        start >= self.scope_start && end <= scope_end
    }

    /// Record actual removal coverage before pruning. Coverage must lie within the bound range.
    pub(crate) fn record_removed(&mut self, start: u64, len: u64) -> bool {
        if !self.bound || self.sealed || self.failed || len == 0 {
            return false;
        }
        let Some(end) = start.checked_add(len) else {
            return false;
        };
        let Some(scope_end) = self.scope_start.checked_add(self.scope_len) else {
            return false;
        };
        if start < self.scope_start || end > scope_end {
            return false;
        }
        match self.removed_start {
            Some(current) => {
                if start < current {
                    self.removed_start = Some(start);
                }
                if end > self.removed_end {
                    self.removed_end = end;
                }
            }
            None => {
                self.removed_start = Some(start);
                self.removed_end = end;
            }
        }
        true
    }

    /// Retain one frame after the mapper has verified capacity and unlinked its parent entry.
    ///
    /// Returns false when the collection is unbound/sealed, the removal is outside its bound
    /// range, or the inline capacity is exhausted; the mapper then restores the parent entry so
    /// the frame stays attached and owned by the tree.
    pub(crate) fn push_within_capacity(&mut self, frame: PhysAddr, virt: u64) -> bool {
        if self.is_full() || !self.record_removed(virt, crate::PAGE_SIZE) {
            return false;
        }
        let Some(slot) = self.frames.get_mut(self.len) else {
            return false;
        };
        *slot = frame;
        self.len = self.len.saturating_add(1);
        true
    }
}
