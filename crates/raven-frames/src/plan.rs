// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pure physical-memory planning for runtime-sized frame allocator metadata.

use super::buddy::{Block, BuddyAllocator, NoPager};
use super::hold::HoldSegment;

/// Physical page size used by the frame planning calculations.
pub const PAGE_SIZE: u64 = 4096;
/// Maximum normalized runs accepted by the planner and metadata cursor.
pub const MAX_BACKING_RUNS: usize = 512;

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
    /// Largest permitted frame count for one buddy instance.
    pub zone_max_frames: u64,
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

/// Bytes of the combined per-frame pin, share and table-state allocation.
///
/// The bootstrap allocates these arrays as one contiguous block per buddy zone: two `u16`
/// counters followed by the `u8` table-ownership state. Simulation and placement must use this
/// exact sizing.
pub const fn hold_bytes_per_frame() -> u64 {
    2 * core::mem::size_of::<u16>() as u64 + core::mem::size_of::<u8>() as u64
}

/// Bytes of per-frame descriptor, hold-counter and table-ownership metadata.
pub const fn metadata_bytes_per_frame() -> u64 {
    core::mem::size_of::<Block>() as u64 + hold_bytes_per_frame()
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

/// Largest permitted power-of-two chunk no larger than `remaining` for `max_frames`.
pub fn chunk_frames_with_limit(remaining: u64, max_frames: u64) -> u64 {
    if remaining == 0 || max_frames == 0 {
        return 0;
    }
    if remaining >= max_frames {
        max_frames
    } else {
        1u64 << (63 - remaining.leading_zeros())
    }
}

/// Largest permitted power-of-two chunk no larger than `remaining`.
pub fn chunk_frames<const ORDERS: usize>(remaining: u64) -> u64 {
    chunk_frames_with_limit(remaining, max_zone_frames::<ORDERS>())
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

/// Best-fit allocator over usable run tails reserved for allocator metadata.
///
/// Every returned physical range lies inside the reserved tail of a usable run, never inside a
/// managed prefix or a reserved reclaim region. Allocations are per buddy instance; remaining
/// space in every usable tail stays available to later allocations.
pub struct MetadataCursor<'a> {
    runs: &'a [Run],
    pages: [u64; MAX_BACKING_RUNS],
    used: [u64; MAX_BACKING_RUNS],
}

impl<'a> MetadataCursor<'a> {
    /// Start allocating from the plan's usable metadata tails.
    pub fn new(runs: &'a [Run], total_pages: u64) -> Self {
        let mut pages = [0u64; MAX_BACKING_RUNS];
        if runs.len() <= MAX_BACKING_RUNS {
            for (index, slot) in pages.iter_mut().enumerate().take(runs.len()) {
                *slot = backing_pages_for_run(runs, total_pages, index).unwrap_or(0);
            }
        }
        Self {
            runs,
            pages,
            used: [0; MAX_BACKING_RUNS],
        }
    }

    /// Allocate one contiguous, aligned byte range from the best-fitting metadata tail.
    pub fn allocate(&mut self, bytes: u64, alignment: u64) -> Option<u64> {
        if bytes == 0 {
            return Some(0);
        }
        if alignment == 0 || !alignment.is_power_of_two() || self.runs.len() > MAX_BACKING_RUNS {
            return None;
        }
        let mut best: Option<(u64, usize, u64, u64, u64)> = None;
        for index in 0..self.runs.len() {
            let pages = *self.pages.get(index)?;
            if pages == 0 {
                continue;
            }
            let run = self.runs.get(index)?;
            let tail_frames = run
                .base_frame
                .checked_add(run.frame_count)?
                .checked_sub(pages)?;
            let arena_base = tail_frames.checked_mul(PAGE_SIZE)?;
            let arena_len = pages.checked_mul(PAGE_SIZE)?;
            let arena_limit = arena_base.checked_add(arena_len)?;
            let used = *self.used.get(index)?;
            let base = arena_base.checked_add(used)?;
            let start = align_up(base, alignment)?;
            let end = start.checked_add(bytes)?;
            if end > arena_limit {
                continue;
            }
            let leftover = arena_limit.checked_sub(end)?;
            if best.is_none_or(|(best_left, _, _, _, _)| leftover < best_left) {
                best = Some((leftover, index, arena_base, start, end));
            }
        }
        let (_, index, arena_base, start, end) = best?;
        let used = self.used.get_mut(index)?;
        *used = end.checked_sub(arena_base)?;
        Some(start)
    }
}

/// Summary produced by the single authoritative metadata layout walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutSummary {
    /// Managed frames left after metadata tails are removed.
    pub managed: u64,
    /// Initially reserved managed frames.
    pub reserved: u64,
    /// Number of buddy/hold zones.
    pub zones: u64,
    /// Exact header bytes reserved for buddy and hold arrays.
    pub header_bytes: u64,
    /// Lowest managed frame, if any.
    pub lowest: Option<u64>,
    /// Highest managed frame, if any.
    pub highest: Option<u64>,
}

/// Kind of one metadata allocation emitted by [`walk_metadata_layout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetadataKind {
    /// Buddy/hold header arrays.
    Header,
    /// Per-zone buddy descriptor array.
    Descriptors,
    /// Combined per-zone pin/share/table-state array.
    Holds,
}

/// One metadata range emitted by [`walk_metadata_layout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetadataAllocation {
    /// Allocation purpose.
    pub kind: MetadataKind,
    /// Physical byte address chosen by the cursor.
    pub physical: u64,
    /// Exact byte length requested.
    pub bytes: u64,
    /// First frame of the associated zone (zero for the header).
    pub base_frame: u64,
    /// Frame count of the associated zone (zero for the header).
    pub frame_count: u64,
}

fn zone_upper_bound(frames: u64, zone_max_frames: u64) -> Option<u64> {
    let extra = u64::from(zone_max_frames.trailing_zeros());
    (frames / zone_max_frames).checked_add(extra)
}

/// Walk the exact metadata allocation sequence used by bootstrap.
///
/// This is the single sizing and placement calculation shared by planning, bootstrap and tests.
/// The visitor receives the header allocation followed by one descriptor allocation and one
/// combined hold/table-state allocation per buddy zone. Returning `false` aborts placement.
pub fn walk_metadata_layout<const ORDERS: usize>(
    runs: &[Run],
    total_pages: u64,
    zone_max_frames: u64,
    mut visit: impl FnMut(MetadataAllocation) -> bool,
) -> Option<LayoutSummary> {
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
        zones = zones.checked_add(chunk_count(remaining, zone_max_frames))?;
        lowest.get_or_insert(run.base_frame);
        let last = run.base_frame.checked_add(remaining - 1)?;
        highest = Some(highest.map_or(last, |current: u64| current.max(last)));
    }
    let zone_count = usize::try_from(zones).ok()?;
    let (_, header_bytes) = header_layout::<ORDERS>(zone_count)?;
    let header_bytes_u64 = u64::try_from(header_bytes).ok()?;
    let mut cursor = MetadataCursor::new(runs, total_pages);
    let header_physical = cursor.allocate(header_bytes_u64, 16)?;
    if !visit(MetadataAllocation {
        kind: MetadataKind::Header,
        physical: header_physical,
        bytes: header_bytes_u64,
        base_frame: 0,
        frame_count: 0,
    }) {
        return None;
    }
    for (index, run) in runs.iter().enumerate() {
        let pages = backing_pages_for_run(runs, total_pages, index)?;
        let mut remaining = run.frame_count.checked_sub(pages)?;
        let mut base = run.base_frame;
        while remaining > 0 {
            let chunk = chunk_frames_with_limit(remaining, zone_max_frames);
            if chunk == 0 {
                return None;
            }
            let descriptors = chunk.checked_mul(core::mem::size_of::<Block>() as u64)?;
            let descriptor_physical = cursor.allocate(
                descriptors,
                u64::try_from(core::mem::align_of::<Block>()).ok()?,
            )?;
            if !visit(MetadataAllocation {
                kind: MetadataKind::Descriptors,
                physical: descriptor_physical,
                bytes: descriptors,
                base_frame: base,
                frame_count: chunk,
            }) {
                return None;
            }
            let holds = chunk.checked_mul(hold_bytes_per_frame())?;
            let holds_physical =
                cursor.allocate(holds, u64::try_from(core::mem::align_of::<u16>()).ok()?)?;
            if !visit(MetadataAllocation {
                kind: MetadataKind::Holds,
                physical: holds_physical,
                bytes: holds,
                base_frame: base,
                frame_count: chunk,
            }) {
                return None;
            }
            base = base.checked_add(chunk)?;
            remaining = remaining.checked_sub(chunk)?;
        }
    }
    Some(LayoutSummary {
        managed,
        reserved,
        zones,
        header_bytes: header_bytes_u64,
        lowest,
        highest,
    })
}

fn simulate_layout<const ORDERS: usize>(
    runs: &[Run],
    total_pages: u64,
    zone_max_frames: u64,
) -> Option<LayoutSummary> {
    walk_metadata_layout::<ORDERS>(runs, total_pages, zone_max_frames, |_| true)
}

fn plan_with_division<const ORDERS: usize>(
    runs: &[Run],
    eligible: u64,
    capacity: u64,
    zone_max_frames: u64,
) -> Option<Plan> {
    let record = record_bytes::<ORDERS>();
    let mut max_zones = 0u64;
    for run in runs {
        let bound = if run.reserved {
            chunk_count(run.frame_count, zone_max_frames)
        } else {
            zone_upper_bound(run.frame_count, zone_max_frames)?
        };
        max_zones = max_zones.checked_add(bound)?;
    }
    let header_bound = max_zones.checked_mul(record)?;
    let payload = eligible
        .checked_mul(metadata_bytes_per_frame())?
        .checked_add(header_bound)?;
    let total_pages = payload.div_ceil(PAGE_SIZE).max(1);
    if total_pages > capacity {
        return None;
    }
    let summary = simulate_layout::<ORDERS>(runs, total_pages, zone_max_frames)?;
    if summary.reserved > summary.managed {
        return None;
    }
    Some(Plan {
        eligible_frames: eligible,
        managed_frames: summary.managed,
        metadata_frames: total_pages,
        reserved_frames: summary.reserved,
        zone_count: summary.zones,
        zone_max_frames,
        header_bytes: summary.header_bytes,
        lowest_managed_frame: summary.lowest,
        highest_managed_frame: summary.highest,
    })
}

/// Plan usable metadata tails and buddy instances without a global frame-count ceiling.
pub fn plan<const ORDERS: usize>(runs: &[Run]) -> Result<Plan, PlanError> {
    if runs.is_empty() {
        return Err(PlanError::Empty);
    }
    if runs.len() > MAX_BACKING_RUNS {
        return Err(PlanError::TooManyRuns);
    }
    let Some(shift) = ORDERS
        .checked_sub(1)
        .and_then(|value| u32::try_from(value).ok())
    else {
        return Err(PlanError::Overflow);
    };
    let max_zone = 1u64.checked_shl(shift).ok_or(PlanError::Overflow)?;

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

    let capacity = free_backing_capacity(runs)?;
    let mut candidate = max_zone;
    loop {
        if let Some(planned) = plan_with_division::<ORDERS>(runs, eligible, capacity, candidate) {
            return Ok(planned);
        }
        if candidate == 1 {
            break;
        }
        candidate >>= 1;
    }
    Err(PlanError::NoMetadataSpace)
}

#[cfg(test)]
#[path = "plan_ut.rs"]
mod tests;
