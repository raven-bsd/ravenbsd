// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Provider worker-lane admission and queue policy.
//!
//! `vfsd` routes one request at a time per distinct provider dependency.  The
//! policy in this module is deliberately separate from the threads, pipes and
//! IPC in the server: it owns the bounded slots, the reserved control/retire
//! capacity and exact per-page coalescing, and can be exercised without a
//! running kernel.
//!
//! The numbers follow the VFS audit: at most 32 mounted provider lanes, eight
//! waiting ordinary/page operations per lane, and eight reserved control/retire
//! slots across the server.  Admission is refused with [`LaneError::Full`]
//! before a request has any effect; the caller turns that into `EAGAIN`.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};

/// Maximum number of distinct provider lanes.
pub const MAX_PROVIDER_LANES: usize = 32;
/// Maximum waiting ordinary or page operations on one lane.
pub const WAIT_SLOTS: usize = 8;
/// Reserved control and retirement slots across the server.
pub const CONTROL_SLOTS: usize = 8;

/// Which FIFO a request belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneKind {
    /// Ordinary namespace or data request.
    Ordinary,
    /// Broker pager request (`PageIn`/`PageOut`).
    Page,
    /// Close/release progress that must not be starved by reads.
    Retire,
    /// Mount, unmount, sync and other control work.
    Control,
}

/// Identity of one page operation for coalescing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PageKey {
    /// Pager object handle.
    pub object: u32,
    /// Byte offset of the page in the object.
    pub offset: u64,
    /// Pager operation kind (`PAGE_IN` or `PAGE_OUT`).
    pub kind: u16,
}

/// Admission failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneError {
    /// A provider cannot depend on the broker itself.
    Cyclic,
    /// The relevant queue has no waiting slot.
    Full,
    /// The server already holds the maximum number of provider lanes.
    NoLanes,
    /// No lane is registered for the scheme.
    Unknown,
}

/// Result of admitting one operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admit {
    /// The operation owns a slot and must be queued.
    Run,
    /// A page operation with the same identity is already in flight; join it.
    Join(u64),
}

/// One admitted slot.  It must be passed back to [`LaneSet::finish`] exactly once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Provider lane, or `None` for control work.
    pub lane: Option<u32>,
    /// Queue class.
    pub kind: LaneKind,
    /// Page identity when this is a page leader.
    pub page: Option<PageKey>,
    /// Monotonic operation id used by joiners.
    pub id: u64,
}

/// A submitted page operation: either a leader or a joiner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageAdmit {
    /// This request owns the page operation.
    Leader(Slot),
    /// Another request owns it; the value is its id.
    Join(u64),
}

/// The provider-lane registry and admission policy.
#[derive(Debug)]
pub struct LaneSet {
    lanes: BTreeMap<String, u32>,
    next_id: u32,
    control: usize,
    retire: usize,
    reserved: usize,
    next_operation: u64,
    pages: BTreeMap<PageKey, u64>,
    waiting: BTreeMap<u32, QueueDepth>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct QueueDepth {
    ordinary: usize,
    page: usize,
    retire: usize,
}

impl Default for LaneSet {
    fn default() -> Self {
        Self::new()
    }
}

impl LaneSet {
    /// Create an empty set.
    pub const fn new() -> Self {
        Self {
            lanes: BTreeMap::new(),
            next_id: 1,
            control: 0,
            retire: 0,
            reserved: 0,
            next_operation: 1,
            pages: BTreeMap::new(),
            waiting: BTreeMap::new(),
        }
    }

    /// Register `scheme` as a provider dependency and return its stable lane id.
    ///
    /// The broker's own scheme names are rejected: a provider that routes back
    /// through `file:` would make a request wait on the broker that serves it.
    pub fn register(&mut self, scheme: &str) -> Result<u32, LaneError> {
        if scheme == "file:" || scheme == "vfs:" {
            return Err(LaneError::Cyclic);
        }
        if let Some(id) = self.lanes.get(scheme) {
            return Ok(*id);
        }
        if self.lanes.len() >= MAX_PROVIDER_LANES {
            return Err(LaneError::NoLanes);
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(LaneError::NoLanes)?;
        self.lanes.insert(scheme.to_string(), id);
        self.waiting.insert(id, QueueDepth::default());
        Ok(id)
    }

    /// Lane id for `scheme`, if registered.
    pub fn lane(&self, scheme: &str) -> Option<u32> {
        self.lanes.get(scheme).copied()
    }

    /// Number of registered provider lanes.
    pub fn len(&self) -> usize {
        self.lanes.len()
    }

    /// Whether no provider lane is registered.
    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty()
    }

    /// Admit one non-page operation on `lane`.
    pub fn admit(&mut self, lane: u32, kind: LaneKind) -> Result<Slot, LaneError> {
        let id = self.next_operation;
        self.next_operation = self
            .next_operation
            .checked_add(1)
            .ok_or(LaneError::NoLanes)?;
        match kind {
            LaneKind::Control => {
                if self.reserved >= CONTROL_SLOTS {
                    return Err(LaneError::Full);
                }
                self.control += 1;
                self.reserved += 1;
                Ok(Slot {
                    lane: None,
                    kind,
                    page: None,
                    id,
                })
            }
            LaneKind::Retire => {
                if self.reserved >= CONTROL_SLOTS {
                    return Err(LaneError::Full);
                }
                let depth = self.waiting.get_mut(&lane).ok_or(LaneError::Unknown)?;
                depth.retire += 1;
                self.retire += 1;
                self.reserved += 1;
                Ok(Slot {
                    lane: Some(lane),
                    kind,
                    page: None,
                    id,
                })
            }
            LaneKind::Ordinary | LaneKind::Page => {
                let depth = self.waiting.get_mut(&lane).ok_or(LaneError::Unknown)?;
                if kind == LaneKind::Page {
                    if depth.page >= WAIT_SLOTS {
                        return Err(LaneError::Full);
                    }
                    depth.page += 1;
                } else {
                    if depth.ordinary >= WAIT_SLOTS {
                        return Err(LaneError::Full);
                    }
                    depth.ordinary += 1;
                }
                Ok(Slot {
                    lane: Some(lane),
                    kind,
                    page: None,
                    id,
                })
            }
        }
    }

    /// Admit one page operation, joining an identical in-flight page.
    ///
    /// Only `PageIn` joins: a `PageOut` carries page contents and must run on
    /// its own request even when the identity matches.
    pub fn admit_page(&mut self, lane: u32, key: PageKey) -> Result<PageAdmit, LaneError> {
        if key.kind == PAGE_IN
            && let Some(id) = self.pages.get(&key)
        {
            return Ok(PageAdmit::Join(*id));
        }
        let mut slot = self.admit(lane, LaneKind::Page)?;
        if key.kind == crate::lanes::PAGE_IN {
            self.pages.insert(key, slot.id);
            slot.page = Some(key);
        }
        Ok(PageAdmit::Leader(slot))
    }

    /// Finish one admitted operation and release its slot.
    pub fn finish(&mut self, slot: Slot) -> Result<(), LaneError> {
        match slot.kind {
            LaneKind::Control => {
                if self.control == 0 || self.reserved == 0 {
                    return Err(LaneError::Unknown);
                }
                self.control -= 1;
                self.reserved -= 1;
            }
            LaneKind::Retire => {
                let depth = self
                    .waiting
                    .get_mut(&slot.lane.ok_or(LaneError::Unknown)?)
                    .ok_or(LaneError::Unknown)?;
                if depth.retire == 0 || self.retire == 0 || self.reserved == 0 {
                    return Err(LaneError::Unknown);
                }
                depth.retire -= 1;
                self.retire -= 1;
                self.reserved -= 1;
            }
            LaneKind::Ordinary | LaneKind::Page => {
                let depth = self
                    .waiting
                    .get_mut(&slot.lane.ok_or(LaneError::Unknown)?)
                    .ok_or(LaneError::Unknown)?;
                if slot.kind == LaneKind::Page {
                    if depth.page == 0 {
                        return Err(LaneError::Unknown);
                    }
                    depth.page -= 1;
                } else {
                    if depth.ordinary == 0 {
                        return Err(LaneError::Unknown);
                    }
                    depth.ordinary -= 1;
                }
                if let Some(key) = slot.page {
                    let current = self.pages.get(&key).copied();
                    if current == Some(slot.id) {
                        self.pages.remove(&key);
                    }
                }
            }
        }
        Ok(())
    }

    /// Finish a page joiner without owning a queue slot.
    pub fn finish_join(&mut self, _id: u64) -> Result<(), LaneError> {
        Ok(())
    }

    /// Waiting ordinary operations on `lane`.
    pub fn ordinary_waiting(&self, lane: u32) -> usize {
        self.waiting.get(&lane).map_or(0, |depth| depth.ordinary)
    }

    /// Waiting page operations on `lane`.
    pub fn page_waiting(&self, lane: u32) -> usize {
        self.waiting.get(&lane).map_or(0, |depth| depth.page)
    }

    /// Waiting retire operations on `lane`.
    pub fn retire_waiting(&self, lane: u32) -> usize {
        self.waiting.get(&lane).map_or(0, |depth| depth.retire)
    }

    /// Waiting control operations across the server.
    pub const fn control_waiting(&self) -> usize {
        self.control
    }

    /// Waiting retire operations across the server.
    pub const fn retire_total(&self) -> usize {
        self.retire
    }

    /// Reserved control and retire operations sharing the eight slots.
    pub const fn reserved_waiting(&self) -> usize {
        self.reserved
    }
}

/// `PagerPacket` kind for a page-in request.
pub const PAGE_IN: u16 = 1;

#[cfg(test)]
#[path = "lanes_ut.rs"]
mod tests;
