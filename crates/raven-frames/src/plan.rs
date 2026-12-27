// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure physical-memory planning for runtime-sized frame allocator metadata.

use super::buddy::{Block, BuddyAllocator, NoPager};
use super::hold::HoldSegment;

/// Physical page size used by the frame planning calculations.
pub const PAGE_SIZE: u64 = 4096;

/// One contiguous physical run eligible for frame management.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// First physical frame number in the run.
    pub base_frame: u64,
    /// Number of consecutive frames in the run.
    pub frame_count: u64,
    /// Whether the run starts reserved for loader or ACPI reclaim.
    pub reserved: bool,
}

/// Why a physical-memory plan could not be produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// No runs were supplied.
    Empty,
    /// A frame number, size or count overflowed.
    Overflow,
    /// Runs were unordered, overlapping or malformed.
    InvalidRuns,
    /// The caller's run buffer cannot hold any more merged runs.
    TooManyRuns,
    /// No usable RAM can hold the metadata and retain managed frames.
    NoMetadataSpace,
}

/// Classification of a boot-map region for frame planning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionClass {
    /// Usable RAM that may supply frames and allocator metadata.
    Usable,
    /// Loader- or ACPI-reclaimable RAM; managed but initially reserved.
    Reclaimable,
}

/// Merge an eligible region into the normalized run list; protected regions pass `None`.
pub fn append_run(
    runs: &mut [Run],
    count: &mut usize,
    base_frame: u64,
    frame_count: u64,
    class: Option<RegionClass>,
) -> Result<(), PlanError> {
    let Some(class) = class else {
        return Ok(());
    };
    if frame_count == 0 {
        return Ok(());
    }
    base_frame
        .checked_add(frame_count)
        .ok_or(PlanError::Overflow)?;
    let reserved = class == RegionClass::Reclaimable;
    if let Some(previous) = count.checked_sub(1).and_then(|index| runs.get_mut(index))
        && previous.reserved == reserved
        && previous.base_frame.checked_add(previous.frame_count) == Some(base_frame)
    {
        previous.frame_count = previous
            .frame_count
            .checked_add(frame_count)
            .ok_or(PlanError::Overflow)?;
        return Ok(());
    }
    if let Some(previous) = count.checked_sub(1).and_then(|index| runs.get(index))
        && base_frame
            < previous
                .base_frame
                .checked_add(previous.frame_count)
                .ok_or(PlanError::Overflow)?
    {
        return Err(PlanError::InvalidRuns);
    }
    let slot = runs.get_mut(*count).ok_or(PlanError::TooManyRuns)?;
    *slot = Run {
        base_frame,
        frame_count,
        reserved,
    };
    *count = count.checked_add(1).ok_or(PlanError::Overflow)?;
    Ok(())
}

/// Runtime metadata plan for all managed physical runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Total eligible physical frames before metadata reservation.
    pub eligible_frames: u64,
    /// Physical frames actually managed by the buddy instances.
    pub managed_frames: u64,
    /// Usable frames permanently reserved for allocator metadata.
    pub metadata_frames: u64,
    /// Managed frames that start reserved for loader or ACPI reclaim.
    pub reserved_frames: u64,
    /// Number of dynamically sized buddy instances.
    pub zone_count: u64,
    /// Exact header bytes reserved for buddy objects and hold segments.
    pub header_bytes: u64,
    /// Lowest managed physical frame, if any.
    pub lowest_managed_frame: Option<u64>,
    /// Highest managed physical frame, if any.
    pub highest_managed_frame: Option<u64>,
}

/// Managed prefix of one run after allocator metadata is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManagedRun {
    /// First managed frame in the run.
    pub base_frame: u64,
    /// Managed frame count in the run.
    pub frame_count: u64,
    /// Whether the managed prefix starts reserved.
    pub reserved: bool,
}

/// Bytes of per-frame descriptor and hold-counter metadata.
pub const fn metadata_bytes_per_frame() -> u64 {
    core::mem::size_of::<Block>() as u64 + 2 * core::mem::size_of::<u16>() as u64
}

/// Largest number of frames one buddy instance can manage for `ORDERS`.
pub fn max_zone_frames<const ORDERS: usize>() -> u64 {
    1u64 << (ORDERS - 1)
}

/// Number of power-of-two buddy instances needed for a contiguous prefix.
pub fn chunk_count(frames: u64, max_frames: u64) -> u64 {
    if frames == 0 || max_frames == 0 {
        return 0;
    }
    frames / max_frames + (frames % max_frames).count_ones() as u64
}

/// Largest permitted power-of-two chunk no larger than `remaining`.
pub fn chunk_frames<const ORDERS: usize>(remaining: u64) -> u64 {
    let max = max_zone_frames::<ORDERS>();
    if remaining >= max {
        max
    } else {
        1u64 << (63 - remaining.leading_zeros())
    }
}

/// Header bytes reserved per buddy instance, including alignment between arrays.
pub fn record_bytes<const ORDERS: usize>() -> u64 {
    let zone = core::mem::size_of::<BuddyAllocator<'static, ORDERS, NoPager>>() as u64;
    let hold_align = core::mem::align_of::<HoldSegment<'static>>() as u64;
    let hold = core::mem::size_of::<HoldSegment<'static>>() as u64;
    align_up(zone, hold_align)
        .unwrap_or(zone)
        .saturating_add(hold)
}

/// Align `value` up to `alignment`, rejecting overflow and non-power-of-two alignment.
pub fn align_up(value: u64, alignment: u64) -> Option<u64> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return None;
    }
    let mask = alignment - 1;
    value.checked_add(mask).map(|v| v & !mask)
}

/// Exact header layout `(holds_offset, total_bytes)` for `zone_count` buddy instances.
pub fn header_layout<const ORDERS: usize>(zone_count: usize) -> Option<(usize, usize)> {
    let zone_size = core::mem::size_of::<BuddyAllocator<'static, ORDERS, NoPager>>();
    let hold_size = core::mem::size_of::<HoldSegment<'static>>();
    let hold_align = core::mem::align_of::<HoldSegment<'static>>();
    let zones_bytes = zone_count.checked_mul(zone_size)?;
    let holds_offset = align_up(
        u64::try_from(zones_bytes).ok()?,
        u64::try_from(hold_align).ok()?,
    )
    .and_then(|offset| usize::try_from(offset).ok())?;
    let holds_bytes = zone_count.checked_mul(hold_size)?;
    let total_bytes = holds_offset.checked_add(holds_bytes)?;
    Some((holds_offset, total_bytes))
}

/// Number of usable tail pages assigned to one free run.
///
/// Metadata is taken greedily from the largest usable runs first, leaving at least one frame in
/// every run that supplies backing storage. Reserved runs never supply metadata storage.
pub fn backing_pages_for_run(runs: &[Run], total_pages: u64, index: usize) -> Option<u64> {
    let run = runs.get(index)?;
    if run.reserved || run.frame_count <= 1 {
        return Some(0);
    }
    let capacity = run.frame_count - 1;
    let mut before = 0u64;
    for (other_index, other) in runs.iter().enumerate() {
        if other.reserved || other.frame_count <= 1 {
            continue;
        }
        let comes_before = other.frame_count > run.frame_count
            || (other.frame_count == run.frame_count && other_index < index);
        if comes_before {
            before = before.saturating_add(other.frame_count - 1);
            if before >= total_pages {
                return Some(0);
            }
        }
    }
    if before >= total_pages {
        return Some(0);
    }
    Some(capacity.min(total_pages - before))
}

/// Total usable tail capacity available for metadata.
fn free_backing_capacity(runs: &[Run]) -> Result<u64, PlanError> {
    let mut capacity = 0u64;
    for run in runs {
        if !run.reserved && run.frame_count > 1 {
            capacity = capacity
                .checked_add(run.frame_count - 1)
                .ok_or(PlanError::Overflow)?;
        }
    }
    Ok(capacity)
}

/// Managed prefix of one run for a completed plan.
pub fn managed_run(plan: &Plan, runs: &[Run], index: usize) -> Option<ManagedRun> {
    let run = runs.get(index)?;
    let pages = backing_pages_for_run(runs, plan.metadata_frames, index)?;
    if pages >= run.frame_count {
        return None;
    }
    let frame_count = run.frame_count - pages;
    if frame_count == 0 || (run.reserved && pages != 0) {
        return None;
    }
    Some(ManagedRun {
        base_frame: run.base_frame,
        frame_count,
        reserved: run.reserved,
    })
}

/// Bump allocator over usable run tails reserved for allocator metadata.
///
/// Every returned physical range lies inside the reserved tail of a usable run, never inside a
/// managed prefix or a reserved reclaim region. Callers use the same deterministic order as the
/// planner: header first, then per-run descriptors and hold counters.
pub struct MetadataCursor<'a> {
    runs: &'a [Run],
    total_pages: u64,
    next_run: usize,
    arena_base: u64,
    arena_len: u64,
    arena_used: u64,
    loaded: bool,
}

impl<'a> MetadataCursor<'a> {
    /// Start allocating from the plan's usable metadata tails.
    pub const fn new(runs: &'a [Run], total_pages: u64) -> Self {
        Self {
            runs,
            total_pages,
            next_run: 0,
            arena_base: 0,
            arena_len: 0,
            arena_used: 0,
            loaded: false,
        }
    }

    /// Allocate one contiguous, aligned byte range from the metadata tails.
    pub fn allocate(&mut self, bytes: u64, alignment: u64) -> Option<u64> {
        if bytes == 0 {
            return Some(0);
        }
        if alignment == 0 || !alignment.is_power_of_two() {
            return None;
        }
        loop {
            if self.loaded && self.arena_used <= self.arena_len {
                let base = self.arena_base.checked_add(self.arena_used)?;
                let start = align_up(base, alignment)?;
                let end = start.checked_add(bytes)?;
                let limit = self.arena_base.checked_add(self.arena_len)?;
                if end <= limit {
                    self.arena_used = end - self.arena_base;
                    return Some(start);
                }
            }
            if self.next_run >= self.runs.len() {
                return None;
            }
            let index = self.next_run;
            self.next_run += 1;
            let pages = backing_pages_for_run(self.runs, self.total_pages, index)?;
            if pages == 0 {
                continue;
            }
            let run = self.runs.get(index)?;
            let tail_frames = run
                .base_frame
                .checked_add(run.frame_count)?
                .checked_sub(pages)?;
            self.arena_base = tail_frames.checked_mul(PAGE_SIZE)?;
            self.arena_len = pages.checked_mul(PAGE_SIZE)?;
            self.arena_used = 0;
            self.loaded = true;
        }
    }
}

struct LayoutSummary {
    managed: u64,
    reserved: u64,
    zones: u64,
    header_bytes: u64,
    lowest: Option<u64>,
    highest: Option<u64>,
}

fn simulate_layout<const ORDERS: usize>(runs: &[Run], total_pages: u64) -> Option<LayoutSummary> {
    let max_zone = max_zone_frames::<ORDERS>();
    let mut managed = 0u64;
    let mut reserved = 0u64;
    let mut zones = 0u64;
    let mut lowest = None;
    let mut highest = None;
    for (index, run) in runs.iter().enumerate() {
        let pages = backing_pages_for_run(runs, total_pages, index)?;
        if pages >= run.frame_count {
            return None;
        }
        let remaining = run.frame_count - pages;
        if remaining == 0 || (run.reserved && pages != 0) {
            return None;
        }
        managed = managed.checked_add(remaining)?;
        if run.reserved {
            reserved = reserved.checked_add(remaining)?;
        }
        zones = zones.checked_add(chunk_count(remaining, max_zone))?;
        lowest.get_or_insert(run.base_frame);
        let last = run.base_frame.checked_add(remaining - 1)?;
        highest = Some(highest.map_or(last, |current: u64| current.max(last)));
    }
    let zone_count = usize::try_from(zones).ok()?;
    let (_, header_bytes) = header_layout::<ORDERS>(zone_count)?;
    let mut cursor = MetadataCursor::new(runs, total_pages);
    cursor.allocate(u64::try_from(header_bytes).ok()?, 16)?;
    for (index, run) in runs.iter().enumerate() {
        let pages = backing_pages_for_run(runs, total_pages, index)?;
        let remaining = run.frame_count - pages;
        if remaining == 0 {
            continue;
        }
        let descriptors = remaining.checked_mul(core::mem::size_of::<Block>() as u64)?;
        cursor.allocate(
            descriptors,
            u64::try_from(core::mem::align_of::<Block>()).ok()?,
        )?;
        let holds = remaining
            .checked_mul(2)?
            .checked_mul(core::mem::size_of::<u16>() as u64)?;
        cursor.allocate(holds, u64::try_from(core::mem::align_of::<u16>()).ok()?)?;
    }
    Some(LayoutSummary {
        managed,
        reserved,
        zones,
        header_bytes: u64::try_from(header_bytes).ok()?,
        lowest,
        highest,
    })
}

/// Plan usable metadata tails and buddy instances without a global frame-count ceiling.
pub fn plan<const ORDERS: usize>(runs: &[Run]) -> Result<Plan, PlanError> {
    if runs.is_empty() {
        return Err(PlanError::Empty);
    }
    let Some(shift) = ORDERS
        .checked_sub(1)
        .and_then(|value| u32::try_from(value).ok())
    else {
        return Err(PlanError::Overflow);
    };
    let max_zone = 1u64.checked_shl(shift).ok_or(PlanError::Overflow)?;
    let zone_bound_extra =
        u64::try_from(ORDERS.saturating_sub(1)).map_err(|_| PlanError::Overflow)?;

    let mut eligible = 0u64;
    let mut previous_end = None;
    for run in runs {
        if run.frame_count == 0 {
            return Err(PlanError::InvalidRuns);
        }
        let Some(end) = run.base_frame.checked_add(run.frame_count) else {
            return Err(PlanError::Overflow);
        };
        if previous_end.is_some_and(|previous| run.base_frame < previous) {
            return Err(PlanError::InvalidRuns);
        }
        previous_end = Some(end);
        eligible = eligible
            .checked_add(run.frame_count)
            .ok_or(PlanError::Overflow)?;
    }

    let mut max_zones = 0u64;
    for run in runs {
        let bound = if run.reserved {
            chunk_count(run.frame_count, max_zone)
        } else {
            (run.frame_count / max_zone)
                .checked_add(zone_bound_extra)
                .ok_or(PlanError::Overflow)?
        };
        max_zones = max_zones.checked_add(bound).ok_or(PlanError::Overflow)?;
    }
    let record = record_bytes::<ORDERS>();
    let header_bound = max_zones.checked_mul(record).ok_or(PlanError::Overflow)?;
    let payload = eligible
        .checked_mul(metadata_bytes_per_frame())
        .and_then(|bytes| bytes.checked_add(header_bound))
        .ok_or(PlanError::Overflow)?;
    let mut total_pages = payload.div_ceil(PAGE_SIZE).max(1);
    let capacity = free_backing_capacity(runs)?;
    if total_pages > capacity {
        return Err(PlanError::NoMetadataSpace);
    }

    while total_pages <= capacity {
        if let Some(summary) = simulate_layout::<ORDERS>(runs, total_pages) {
            if summary.reserved > summary.managed {
                return Err(PlanError::Overflow);
            }
            return Ok(Plan {
                eligible_frames: eligible,
                managed_frames: summary.managed,
                metadata_frames: total_pages,
                reserved_frames: summary.reserved,
                zone_count: summary.zones,
                header_bytes: summary.header_bytes,
                lowest_managed_frame: summary.lowest,
                highest_managed_frame: summary.highest,
            });
        }
        total_pages = total_pages.checked_add(1).ok_or(PlanError::Overflow)?;
    }
    Err(PlanError::NoMetadataSpace)
}

#[cfg(test)]
#[path = "plan_ut.rs"]
mod tests;
