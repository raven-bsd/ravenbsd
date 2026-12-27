// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Runtime-sized pool of existing buddy allocators over discontiguous physical memory.

use super::buddy::{BuddyAllocator, BuddyError, FrameState, NoPager};
use super::cache::FrameSource;
use super::plan::align_up;

/// Aggregate frame-pool accounting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Total managed frames across all buddy instances.
    pub total: u64,
    /// Free managed frames.
    pub free: u64,
    /// Managed frames reserved from allocation.
    pub reserved: u64,
    /// Number of buddy instances.
    pub zones: usize,
    /// Lowest managed physical frame.
    pub lowest_frame: Option<u64>,
    /// Highest managed physical frame.
    pub highest_frame: Option<u64>,
}

/// A sorted collection of buddy allocators with aggregate counters and fast lookup.
pub struct FramePool<'a, const ORDERS: usize> {
    zones: &'a mut [BuddyAllocator<'a, ORDERS, NoPager>],
    cursor: usize,
    total: u64,
    free: u64,
    reserved: u64,
}

impl<'a, const ORDERS: usize> FramePool<'a, ORDERS> {
    /// Validate sorted non-overlapping buddies and build their aggregate pool.
    pub fn new(zones: &'a mut [BuddyAllocator<'a, ORDERS, NoPager>]) -> Result<Self, BuddyError> {
        if zones.is_empty() {
            return Err(BuddyError::OutOfRange);
        }
        let mut previous_end = None;
        let mut total = 0u64;
        for zone in zones.iter() {
            let frame_count = zone.frame_count();
            if frame_count == 0 || !frame_count.is_power_of_two() {
                return Err(BuddyError::OutOfRange);
            }
            let Some(end) = zone.base_frame().checked_add(frame_count) else {
                return Err(BuddyError::OutOfRange);
            };
            if previous_end.is_some_and(|previous| zone.base_frame() < previous) {
                return Err(BuddyError::OutOfRange);
            }
            previous_end = Some(end);
            total = total
                .checked_add(frame_count)
                .ok_or(BuddyError::OutOfRange)?;
            if zone.free_frames() != frame_count || zone.stats().reserved != 0 {
                return Err(BuddyError::OutOfRange);
            }
        }
        Ok(Self {
            zones,
            cursor: 0,
            total,
            free: total,
            reserved: 0,
        })
    }

    /// Aggregate accounting for the pool.
    pub fn stats(&self) -> PoolStats {
        let first = self.zones.first().map(BuddyAllocator::base_frame);
        let highest = self.zones.last().and_then(|zone| {
            zone.base_frame()
                .checked_add(zone.frame_count())
                .map(|end| end - 1)
        });
        PoolStats {
            total: self.total,
            free: self.free,
            reserved: self.reserved,
            zones: self.zones.len(),
            lowest_frame: first,
            highest_frame: highest,
        }
    }

    /// Current free frame count.
    pub fn free_frames(&self) -> u64 {
        self.free
    }

    /// Number of buddy instances.
    pub fn zone_count(&self) -> usize {
        self.zones.len()
    }

    /// Half-open frame bounds of one buddy instance.
    pub fn zone_bounds(&self, index: usize) -> Option<(u64, u64)> {
        let zone = self.zones.get(index)?;
        Some((
            zone.base_frame(),
            zone.base_frame().checked_add(zone.frame_count())?,
        ))
    }

    /// Allocate one order-0 frame, skipping exhausted buddies without rescanning them.
    pub fn alloc_frame(&mut self) -> Result<u64, BuddyError> {
        if self.free == 0 {
            return Err(BuddyError::OutOfFrames);
        }
        let zone_count = self.zones.len();
        if self.cursor >= zone_count {
            self.cursor = 0;
        }
        let mut visited = 0usize;
        while visited < zone_count {
            let index = self.cursor;
            let Some(zone) = self.zones.get_mut(index) else {
                return Err(BuddyError::OutOfRange);
            };
            let result = if zone.free_frames() == 0 {
                Err(BuddyError::OutOfFrames)
            } else {
                zone.alloc(0)
            };
            match result {
                Ok(frame) => {
                    let exhausted = zone.free_frames() == 0;
                    self.free = self.free.checked_sub(1).ok_or(BuddyError::OutOfRange)?;
                    if exhausted {
                        self.advance_cursor();
                    }
                    return Ok(frame);
                }
                Err(BuddyError::OutOfFrames) => {
                    self.advance_cursor();
                    visited += 1;
                }
                Err(error) => return Err(error),
            }
        }
        Err(BuddyError::OutOfFrames)
    }

    /// Free one allocated frame.
    pub fn free_frame(&mut self, frame: u64) -> Result<(), BuddyError> {
        let Some(index) = self.zone_index(frame) else {
            return Err(BuddyError::OutOfRange);
        };
        let state = self
            .zones
            .get(index)
            .and_then(|zone| zone.state(frame))
            .ok_or(BuddyError::OutOfRange)?;
        match state {
            FrameState::Free => Err(BuddyError::DoubleFree),
            FrameState::Reserved => self.release_frame(frame),
            FrameState::Allocated => {
                let zone = self.zones.get_mut(index).ok_or(BuddyError::OutOfRange)?;
                zone.free(frame, 0)?;
                self.free = self.free.checked_add(1).ok_or(BuddyError::OutOfRange)?;
                self.revisit(index);
                Ok(())
            }
        }
    }

    /// Release one allocated or reserved order-0 frame for reclaim.
    pub fn release_frame(&mut self, frame: u64) -> Result<(), BuddyError> {
        let Some(index) = self.zone_index(frame) else {
            return Err(BuddyError::OutOfRange);
        };
        let state = self
            .zones
            .get(index)
            .and_then(|zone| zone.state(frame))
            .ok_or(BuddyError::OutOfRange)?;
        if state == FrameState::Free {
            return Err(BuddyError::DoubleFree);
        }
        {
            let zone = self.zones.get_mut(index).ok_or(BuddyError::OutOfRange)?;
            zone.release(frame)?;
        }
        if state == FrameState::Reserved {
            self.reserved = self.reserved.checked_sub(1).ok_or(BuddyError::OutOfRange)?;
        }
        self.free = self.free.checked_add(1).ok_or(BuddyError::OutOfRange)?;
        self.revisit(index);
        Ok(())
    }

    /// Reserve a contiguous frame range so it cannot be allocated.
    pub fn reserve_range(&mut self, frame: u64, count: u64) -> Result<(), BuddyError> {
        if count == 0 {
            return Err(BuddyError::ZeroSize);
        }
        let Some(end) = frame.checked_add(count) else {
            return Err(BuddyError::OutOfRange);
        };
        let mut current = frame;
        while current < end {
            let Some(index) = self.zone_index(current) else {
                return Err(BuddyError::OutOfRange);
            };
            let zone = self.zones.get(index).ok_or(BuddyError::OutOfRange)?;
            let zone_end = zone
                .base_frame()
                .checked_add(zone.frame_count())
                .ok_or(BuddyError::OutOfRange)?;
            let chunk_end = end.min(zone_end);
            let mut probe = current;
            while probe < chunk_end {
                if zone.state(probe) != Some(FrameState::Free) {
                    return Err(BuddyError::Occupied);
                }
                probe = probe.checked_add(1).ok_or(BuddyError::OutOfRange)?;
            }
            current = chunk_end;
        }

        current = frame;
        while current < end {
            let index = self.zone_index(current).ok_or(BuddyError::OutOfRange)?;
            let (chunk_end, chunk) = {
                let zone = self.zones.get_mut(index).ok_or(BuddyError::OutOfRange)?;
                let zone_end = zone
                    .base_frame()
                    .checked_add(zone.frame_count())
                    .ok_or(BuddyError::OutOfRange)?;
                let chunk_end = end.min(zone_end);
                let chunk = chunk_end - current;
                zone.reserve(current, chunk)?;
                (chunk_end, chunk)
            };
            self.reserved = self
                .reserved
                .checked_add(chunk)
                .ok_or(BuddyError::OutOfRange)?;
            self.free = self.free.checked_sub(chunk).ok_or(BuddyError::OutOfRange)?;
            current = chunk_end;
        }
        Ok(())
    }

    /// Current state of one managed frame.
    pub fn state(&self, frame: u64) -> Option<FrameState> {
        let index = self.zone_index(frame)?;
        self.zones.get(index)?.state(frame)
    }

    /// Allocate a physically contiguous run, including across adjacent buddy boundaries.
    pub fn alloc_contiguous_range(
        &mut self,
        count: u64,
        align: u64,
        min_frame: u64,
        max_frame: u64,
    ) -> Result<u64, BuddyError> {
        if count == 0 {
            return Err(BuddyError::ZeroSize);
        }
        if align == 0 || !align.is_power_of_two() {
            return Err(BuddyError::Misaligned);
        }
        if self.free < count {
            return Err(BuddyError::OutOfFrames);
        }
        let first = self
            .zones
            .first()
            .ok_or(BuddyError::OutOfRange)?
            .base_frame();
        let last_end = self
            .zones
            .last()
            .ok_or(BuddyError::OutOfRange)?
            .base_frame()
            .checked_add(
                self.zones
                    .last()
                    .ok_or(BuddyError::OutOfRange)?
                    .frame_count(),
            )
            .ok_or(BuddyError::OutOfRange)?;
        let lower = min_frame.max(first);
        let limit = max_frame.min(last_end);
        if count > limit.saturating_sub(lower) {
            return Err(BuddyError::OutOfFrames);
        }
        let mut candidate = align_up(lower, align).ok_or(BuddyError::OutOfRange)?;

        loop {
            let Some(run_end) = candidate.checked_add(count) else {
                return Err(BuddyError::OutOfRange);
            };
            if run_end > limit {
                return Err(BuddyError::OutOfFrames);
            }
            let mut current = candidate;
            let mut allocated_end = candidate;
            let mut next_candidate = None;
            while current < run_end {
                let Some(index) = self.zone_index(current) else {
                    let next_index = self
                        .zones
                        .partition_point(|zone| zone.base_frame() <= current);
                    let next_base = self
                        .zones
                        .get(next_index)
                        .map_or(limit, BuddyAllocator::base_frame);
                    next_candidate = Some(next_base);
                    break;
                };
                let zone = self.zones.get_mut(index).ok_or(BuddyError::OutOfRange)?;
                if zone.alloc_at(current, 0).is_ok() {
                    current = current.checked_add(1).ok_or(BuddyError::OutOfRange)?;
                    allocated_end = current;
                } else {
                    next_candidate = Some(current.checked_add(1).ok_or(BuddyError::OutOfRange)?);
                    break;
                }
            }
            if next_candidate.is_none() && current == run_end {
                self.free = self
                    .free
                    .checked_sub(count)
                    .ok_or(BuddyError::OutOfFrames)?;
                if let Some(index) = self.zone_index(candidate) {
                    self.cursor = index;
                }
                return Ok(candidate);
            }

            let mut rollback = candidate;
            while rollback < allocated_end {
                if let Some(index) = self.zone_index(rollback)
                    && let Some(zone) = self.zones.get_mut(index)
                {
                    let _ = zone.free(rollback, 0);
                }
                rollback = rollback.checked_add(1).ok_or(BuddyError::OutOfRange)?;
            }
            let Some(hint) = next_candidate else {
                return Err(BuddyError::OutOfFrames);
            };
            candidate = align_up(hint, align).ok_or(BuddyError::OutOfRange)?;
        }
    }

    fn zone_index(&self, frame: u64) -> Option<usize> {
        let index = self.zones.partition_point(|zone| {
            zone.base_frame()
                .checked_add(zone.frame_count())
                .is_some_and(|end| end <= frame)
        });
        self.zones
            .get(index)
            .filter(|zone| zone.contains(frame))
            .map(|_| index)
    }

    fn revisit(&mut self, index: usize) {
        if index < self.cursor {
            self.cursor = index;
        }
    }

    fn advance_cursor(&mut self) {
        let zone_count = self.zones.len();
        if zone_count == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = if self
            .cursor
            .checked_add(1)
            .is_some_and(|next| next < zone_count)
        {
            self.cursor + 1
        } else {
            0
        };
    }
}

impl<const ORDERS: usize> FrameSource for FramePool<'_, ORDERS> {
    fn alloc_frame(&mut self) -> Result<u64, BuddyError> {
        FramePool::alloc_frame(self)
    }

    fn free_frame(&mut self, frame: u64) -> Result<(), BuddyError> {
        FramePool::free_frame(self, frame)
    }
}

#[cfg(test)]
#[path = "pool_ut.rs"]
mod tests;
