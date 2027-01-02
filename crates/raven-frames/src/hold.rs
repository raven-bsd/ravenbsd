// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Dynamically provisioned per-frame pin and copy-on-write share counters.

use super::plan::PAGE_SIZE;

/// One pin count bit and its deferred-free flag, indexed by physical frame identity.
pub const PIN_COUNT_MASK: u16 = 0x7fff;
/// The mapping teardown reached a pinned frame; the last unpin frees it.
pub const PIN_PENDING_FREE: u16 = 0x8000;

/// Result of one batched pin or unpin transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PinBatch {
    /// Pins taken or dropped by this batch.
    pub holds: u64,
    /// Pins dropped by this batch.
    pub releases: u64,
    /// Frame-identity lookups performed by this batch.
    pub lookups: u64,
    /// Held-page key comparisons performed by this batch (zero for direct identity lookup).
    pub compares: u64,
    /// Physical-segment comparisons performed by this batch.
    pub range_compares: u64,
    /// Registry lock acquisitions made by this batch.
    pub locks: u64,
    /// Frames actually freed after their last pin released a deferred free.
    pub freed: u64,
}

/// Ordinary non-page-table frame.
pub const TABLE_NORMAL: u8 = 0;
/// Page-table frame allocated for construction but not yet linked/published.
pub const TABLE_CONSTRUCTION: u8 = 1;
/// Linked/live page-table frame owned by a page-table tree.
pub const TABLE_LIVE: u8 = 2;
/// Detached page-table frame awaiting validated architectural retirement.
pub const TABLE_DETACHED: u8 = 3;
/// Page-table frame in the non-freeable transition state while the allocator commits a return.
pub const TABLE_RELEASING: u8 = 4;
/// Page-table frame admitted for publication but not yet published (prepublication rollback only).
pub const TABLE_ADMITTED: u8 = 5;
/// Page-table frame whose exceptional transition was preserved in the quarantine ledger.
pub const TABLE_QUARANTINED: u8 = 6;

/// Per-frame hold counters and table-ownership state for one managed physical segment.
pub struct HoldSegment<'a> {
    /// First physical frame number in this segment.
    pub base_frame: u64,
    /// Number of frames covered by all state arrays.
    pub frame_count: u64,
    /// Pin state indexed by `frame - base_frame`.
    pub pins: &'a mut [u16],
    /// Copy-on-write owner state indexed by `frame - base_frame`.
    pub shares: &'a mut [u16],
    /// Page-table ownership state indexed by `frame - base_frame`.
    pub tables: &'a mut [u8],
}

/// Why a hold table could not be constructed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldError {
    /// No segments were supplied.
    Empty,
    /// A segment's counters do not match its declared frame count.
    InvalidSegment,
    /// Segment ranges or counts overflow or overlap.
    InvalidRanges,
}

impl core::fmt::Display for HoldError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            HoldError::Empty => f.write_str("hold table is empty"),
            HoldError::InvalidSegment => f.write_str("hold counter length mismatch"),
            HoldError::InvalidRanges => f.write_str("hold segment ranges are invalid"),
        }
    }
}

/// Sorted physical-segment counter table.
pub struct HoldTable<'a> {
    segments: &'a mut [HoldSegment<'a>],
}

impl<'a> HoldTable<'a> {
    /// Validate sorted, non-overlapping hold segments.
    pub fn new(segments: &'a mut [HoldSegment<'a>]) -> Result<Self, HoldError> {
        if segments.is_empty() {
            return Err(HoldError::Empty);
        }
        let mut previous_end = None;
        for segment in segments.iter() {
            if segment.frame_count == 0
                || usize::try_from(segment.frame_count).ok() != Some(segment.pins.len())
                || usize::try_from(segment.frame_count).ok() != Some(segment.shares.len())
                || usize::try_from(segment.frame_count).ok() != Some(segment.tables.len())
            {
                return Err(HoldError::InvalidSegment);
            }
            let Some(end) = segment.base_frame.checked_add(segment.frame_count) else {
                return Err(HoldError::InvalidRanges);
            };
            if previous_end.is_some_and(|previous| segment.base_frame < previous) {
                return Err(HoldError::InvalidRanges);
            }
            previous_end = Some(end);
        }
        Ok(Self { segments })
    }

    /// Pin all frames in one batch.
    pub fn pin<T>(
        &mut self,
        frames: &[T],
        address: impl Fn(&T) -> u64,
        batch: &mut PinBatch,
    ) -> bool {
        for frame in frames {
            let (found, comparisons) = self.locate(address(frame));
            batch.range_compares = batch.range_compares.saturating_add(comparisons);
            let Some((segment, offset)) = found else {
                return false;
            };
            let Some(entry) = self
                .segments
                .get(segment)
                .and_then(|segment| segment.pins.get(offset))
                .copied()
            else {
                return false;
            };
            if entry & PIN_COUNT_MASK == PIN_COUNT_MASK {
                return false;
            }
        }
        for (applied, frame) in frames.iter().enumerate() {
            let (found, comparisons) = self.locate(address(frame));
            batch.range_compares = batch.range_compares.saturating_add(comparisons);
            let Some((segment, offset)) = found else {
                self.rollback(frames, &address, applied);
                return false;
            };
            batch.lookups = batch.lookups.saturating_add(1);
            let Some(entry) = self
                .segments
                .get(segment)
                .and_then(|segment| segment.pins.get(offset))
                .copied()
            else {
                self.rollback(frames, &address, applied);
                return false;
            };
            let count = entry & PIN_COUNT_MASK;
            let Some(next) = count
                .checked_add(1)
                .filter(|value| *value <= PIN_COUNT_MASK)
            else {
                self.rollback(frames, &address, applied);
                return false;
            };
            let Some(slot) = self
                .segments
                .get_mut(segment)
                .and_then(|segment| segment.pins.get_mut(offset))
            else {
                self.rollback(frames, &address, applied);
                return false;
            };
            *slot = (entry & PIN_PENDING_FREE) | next;
            batch.holds = batch.holds.saturating_add(1);
        }
        true
    }

    /// Unpin one reference to every frame and compact deferred frees into the prefix.
    pub fn unpin<T>(
        &mut self,
        frames: &mut [T],
        address: impl Fn(&T) -> u64,
        batch: &mut PinBatch,
    ) -> usize {
        let mut released = 0usize;
        for position in 0..frames.len() {
            let Some(frame) = frames.get(position) else {
                break;
            };
            let (found, comparisons) = self.locate(address(frame));
            batch.range_compares = batch.range_compares.saturating_add(comparisons);
            let Some((segment, offset)) = found else {
                continue;
            };
            batch.lookups = batch.lookups.saturating_add(1);
            let Some(entry) = self
                .segments
                .get(segment)
                .and_then(|segment| segment.pins.get(offset))
                .copied()
            else {
                continue;
            };
            let count = entry & PIN_COUNT_MASK;
            if count == 0 {
                continue;
            }
            batch.releases = batch.releases.saturating_add(1);
            if count == 1 {
                if let Some(slot) = self
                    .segments
                    .get_mut(segment)
                    .and_then(|segment| segment.pins.get_mut(offset))
                {
                    *slot = 0;
                }
                if entry & PIN_PENDING_FREE != 0 {
                    frames.swap(released, position);
                    released += 1;
                }
            } else if let Some(slot) = self
                .segments
                .get_mut(segment)
                .and_then(|segment| segment.pins.get_mut(offset))
            {
                *slot = (entry & PIN_PENDING_FREE) | (count - 1);
            }
        }
        released
    }

    /// Mark the frame's mapping gone and defer its free to the last unpin.
    pub fn defer(&mut self, physical: u64) -> bool {
        let (found, _) = self.locate(physical);
        let Some((segment, offset)) = found else {
            return false;
        };
        let Some(slot) = self
            .segments
            .get_mut(segment)
            .and_then(|segment| segment.pins.get_mut(offset))
        else {
            return false;
        };
        if *slot & PIN_COUNT_MASK == 0 {
            return false;
        }
        *slot |= PIN_PENDING_FREE;
        true
    }

    /// Record one additional address-space owner.
    pub fn share(&mut self, physical: u64) -> bool {
        let (found, _) = self.locate(physical);
        let Some((segment, offset)) = found else {
            return false;
        };
        let Some(slot) = self
            .segments
            .get_mut(segment)
            .and_then(|segment| segment.shares.get_mut(offset))
        else {
            return false;
        };
        *slot = if *slot == 0 {
            2
        } else {
            slot.saturating_add(1)
        };
        true
    }

    /// True when more than one address space owns the frame.
    pub fn is_shared(&self, physical: u64) -> bool {
        self.share_count(physical) != 0
    }

    /// Drop one shared owner, preserving the last owner.
    pub fn release_shared(&mut self, physical: u64) {
        let (found, _) = self.locate(physical);
        let Some((segment, offset)) = found else {
            return;
        };
        let Some(slot) = self
            .segments
            .get_mut(segment)
            .and_then(|segment| segment.shares.get_mut(offset))
        else {
            return;
        };
        *slot = if *slot > 2 {
            slot.saturating_sub(1)
        } else if *slot != 0 {
            0
        } else {
            return;
        };
    }

    /// Current pin count and deferred-free flag.
    pub fn pin_state(&self, physical: u64) -> (u16, bool) {
        let (found, _) = self.locate(physical);
        let entry = found
            .and_then(|(segment, offset)| {
                self.segments
                    .get(segment)
                    .and_then(|segment| segment.pins.get(offset))
                    .copied()
            })
            .unwrap_or(0);
        (entry & PIN_COUNT_MASK, entry & PIN_PENDING_FREE != 0)
    }

    /// Current copy-on-write owner count encoding.
    pub fn share_count(&self, physical: u64) -> u16 {
        let (found, _) = self.locate(physical);
        found
            .and_then(|(segment, offset)| {
                self.segments
                    .get(segment)
                    .and_then(|segment| segment.shares.get(offset))
                    .copied()
            })
            .unwrap_or(0)
    }

    /// Page-table ownership state for `physical`, if it lies in a managed segment.
    pub fn table_state(&self, physical: u64) -> Option<u8> {
        let (found, _) = self.locate(physical);
        found.and_then(|(segment, offset)| {
            self.segments
                .get(segment)
                .and_then(|segment| segment.tables.get(offset))
                .copied()
        })
    }

    /// Transition a managed frame's table state from `expected` to `next`.
    ///
    /// Returns false when the frame is outside the table or its current state differs from
    /// `expected`; the stored state is unchanged on failure.
    pub fn transition_table(&mut self, physical: u64, expected: u8, next: u8) -> bool {
        let (found, _) = self.locate(physical);
        let Some((segment, offset)) = found else {
            return false;
        };
        let Some(slot) = self
            .segments
            .get_mut(segment)
            .and_then(|segment| segment.tables.get_mut(offset))
        else {
            return false;
        };
        if *slot != expected {
            return false;
        }
        *slot = next;
        true
    }

    fn rollback<T>(&mut self, frames: &[T], address: &impl Fn(&T) -> u64, applied: usize) {
        for frame in frames.iter().take(applied) {
            let (found, _) = self.locate(address(frame));
            let Some((segment, offset)) = found else {
                continue;
            };
            let Some(slot) = self
                .segments
                .get_mut(segment)
                .and_then(|segment| segment.pins.get_mut(offset))
            else {
                continue;
            };
            let count = *slot & PIN_COUNT_MASK;
            if count != 0 {
                *slot = (*slot & PIN_PENDING_FREE) | (count - 1);
            }
        }
    }

    fn locate(&self, physical: u64) -> (Option<(usize, usize)>, u64) {
        let frame = physical / PAGE_SIZE;
        let mut low = 0usize;
        let mut high = self.segments.len();
        let mut comparisons = 0u64;
        while low < high {
            let middle = low + (high - low) / 2;
            comparisons = comparisons.saturating_add(1);
            let Some(segment) = self.segments.get(middle) else {
                return (None, comparisons);
            };
            let Some(end) = segment.base_frame.checked_add(segment.frame_count) else {
                return (None, comparisons);
            };
            if frame < segment.base_frame {
                high = middle;
            } else if frame >= end {
                low = middle + 1;
            } else {
                let Ok(offset) = usize::try_from(frame - segment.base_frame) else {
                    return (None, comparisons);
                };
                return (Some((middle, offset)), comparisons);
            }
        }
        (None, comparisons)
    }
}

#[cfg(test)]
#[path = "hold_ut.rs"]
mod tests;
