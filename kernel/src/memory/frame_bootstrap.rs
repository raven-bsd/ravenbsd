// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Early frame-allocator metadata planning and physical bootstrap.

use raven_bootinfo::{MemoryKind, MemoryRegion};

use super::buddy::{Block, NoPager};
use super::hold::{HoldSegment, HoldTable};
use super::plan;
use super::pool::FramePool;
use super::{Buddy, DirectMap, FrameInitError, ORDERS, PAGE_SIZE};

/// Maximum validated regions accepted from the boot handoff.
pub(super) const MAX_FRAME_RUNS: usize = 512;

fn trackable_kind(kind: Option<MemoryKind>) -> Option<plan::RegionClass> {
    match kind {
        Some(MemoryKind::Usable) => Some(plan::RegionClass::Usable),
        Some(MemoryKind::LoaderReclaimable | MemoryKind::AcpiReclaimable) => {
            Some(plan::RegionClass::Reclaimable)
        }
        _ => None,
    }
}

/// Normalize the boot map into merged usable and reclaimable runs inside the direct map.
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
pub(super) fn collect_frame_runs(
    map: &[MemoryRegion],
    direct_map: DirectMap,
    runs: &mut [plan::Run; MAX_FRAME_RUNS],
) -> Result<(usize, u64), FrameInitError> {
    let mut count = 0usize;
    let mut eligible_frames = 0u64;
    for region in map {
        let class = trackable_kind(region.kind());
        if class.is_some() {
            eligible_frames = eligible_frames
                .checked_add(region.len / PAGE_SIZE)
                .ok_or(FrameInitError::Overflow)?;
        }
        let Some(class) = class else {
            continue;
        };
        let end = region.end().ok_or(FrameInitError::Overflow)?;
        let start = region.base.max(direct_map.base);
        let end = end.min(direct_map.end);
        if end <= start {
            continue;
        }
        if !start.is_multiple_of(PAGE_SIZE) || !end.is_multiple_of(PAGE_SIZE) {
            return Err(FrameInitError::Overflow);
        }
        let base_frame = start / PAGE_SIZE;
        let frame_count = (end - start) / PAGE_SIZE;
        plan::append_run(runs, &mut count, base_frame, frame_count, Some(class))
            .map_err(plan_error)?;
    }
    Ok((count, eligible_frames))
}

pub(super) fn plan_error(error: plan::PlanError) -> FrameInitError {
    match error {
        plan::PlanError::Empty => FrameInitError::NoUsableRegion,
        plan::PlanError::TooManyRuns => FrameInitError::TooManyRegions,
        plan::PlanError::Overflow | plan::PlanError::InvalidRuns => FrameInitError::Overflow,
        plan::PlanError::NoMetadataSpace => FrameInitError::NoMetadataSpace,
    }
}

fn hhdm_pointer(hhdm: u64, physical: u64) -> Result<*mut u8, FrameInitError> {
    hhdm.checked_add(physical)
        .map(|address| address as *mut u8)
        .ok_or(FrameInitError::Overflow)
}

/// Allocate metadata from usable tails and construct all buddy and hold instances.
///
/// Every metadata range is part of a usable tail that the planner removed from the managed
/// prefix, so these ranges are reserved by absence before the pool is published.
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
pub(super) fn build_pool_and_holds(
    planned: &plan::Plan,
    runs: &[plan::Run],
    hhdm: u64,
) -> Result<(FramePool<'static, ORDERS>, HoldTable<'static>), FrameInitError> {
    let zone_count = usize::try_from(planned.zone_count).map_err(|_| FrameInitError::Overflow)?;
    if zone_count == 0 {
        return Err(FrameInitError::Overflow);
    }
    let (hold_offset, header_used) =
        plan::header_layout::<ORDERS>(zone_count).ok_or(FrameInitError::Overflow)?;
    if u64::try_from(header_used).ok() != Some(planned.header_bytes) {
        return Err(FrameInitError::Overflow);
    }
    let mut cursor = plan::MetadataCursor::new(runs, planned.metadata_frames);
    let header_physical = cursor
        .allocate(planned.header_bytes, 16)
        .ok_or(FrameInitError::NoMetadataSpace)?;
    let header_ptr = hhdm_pointer(hhdm, header_physical)?;
    let zones_ptr = header_ptr.cast::<Buddy<'static>>();
    let holds_ptr = header_ptr
        .wrapping_add(hold_offset)
        .cast::<HoldSegment<'static>>();
    let mut zones_written = 0usize;
    let mut holds_written = 0usize;

    for index in 0..runs.len() {
        let Some(managed) = plan::managed_run(planned, runs, index) else {
            continue;
        };
        let mut remaining = managed.frame_count;
        let mut base = managed.base_frame;
        while remaining > 0 {
            let chunk = plan::chunk_frames_with_limit(remaining, planned.zone_max_frames);
            let chunk_len = usize::try_from(chunk).map_err(|_| FrameInitError::Overflow)?;
            if zones_written >= zone_count || holds_written >= zone_count || chunk == 0 {
                return Err(FrameInitError::Overflow);
            }
            let descriptor_bytes = chunk
                .checked_mul(core::mem::size_of::<Block>() as u64)
                .ok_or(FrameInitError::Overflow)?;
            let descriptor_physical = cursor
                .allocate(descriptor_bytes, core::mem::align_of::<Block>() as u64)
                .ok_or(FrameInitError::NoMetadataSpace)?;
            let holds_bytes = chunk
                .checked_mul(
                    2u64.checked_mul(core::mem::size_of::<u16>() as u64)
                        .and_then(|bytes| bytes.checked_add(core::mem::size_of::<u8>() as u64))
                        .ok_or(FrameInitError::Overflow)?,
                )
                .ok_or(FrameInitError::Overflow)?;
            let holds_physical = cursor
                .allocate(holds_bytes, core::mem::align_of::<u16>() as u64)
                .ok_or(FrameInitError::NoMetadataSpace)?;
            let block_ptr = hhdm_pointer(hhdm, descriptor_physical)?.cast::<Block>();
            let holds_ptr_u16 = hhdm_pointer(hhdm, holds_physical)?.cast::<u16>();
            // SAFETY: the hold allocation reserves two u16 counters plus one state byte per
            // frame; offsetting past the two counter arrays stays within that allocation.
            let tables_ptr = unsafe {
                hhdm_pointer(hhdm, holds_physical)?
                    .add(chunk_len.saturating_mul(2 * core::mem::size_of::<u16>()))
            };
            // SAFETY: the backing range is a reserved usable-RAM tail mapped through the active
            // direct map, and every descriptor, counter and table-state byte is initialized
            // exactly once before typed slices are exposed.
            unsafe {
                for descriptor in 0..chunk_len {
                    block_ptr.add(descriptor).write(Block::zeroed());
                }
                core::ptr::write_bytes(holds_ptr_u16, 0, chunk_len * 2);
                core::ptr::write_bytes(tables_ptr, 0, chunk_len);
            }
            // SAFETY: the descriptor, pin, share and table-state ranges are disjoint, initialized
            // allocations within this zone's reserved metadata backing.
            let (block_chunk, pin_chunk, share_chunk, table_chunk) = unsafe {
                (
                    core::slice::from_raw_parts_mut(block_ptr, chunk_len),
                    core::slice::from_raw_parts_mut(holds_ptr_u16, chunk_len),
                    core::slice::from_raw_parts_mut(holds_ptr_u16.add(chunk_len), chunk_len),
                    core::slice::from_raw_parts_mut(tables_ptr.cast::<u8>(), chunk_len),
                )
            };
            let buddy = Buddy::with_pager(block_chunk, base, chunk, NoPager)
                .map_err(|_| FrameInitError::Overflow)?;
            let segment = HoldSegment {
                base_frame: base,
                frame_count: chunk,
                pins: pin_chunk,
                shares: share_chunk,
                tables: table_chunk,
            };
            // SAFETY: `zones_written` and `holds_written` are bounded by the reserved header
            // capacity and each array slot is written exactly once before slice publication.
            unsafe {
                zones_ptr.add(zones_written).write(buddy);
                holds_ptr.add(holds_written).write(segment);
            }
            zones_written = zones_written
                .checked_add(1)
                .ok_or(FrameInitError::Overflow)?;
            holds_written = holds_written
                .checked_add(1)
                .ok_or(FrameInitError::Overflow)?;
            base = base.checked_add(chunk).ok_or(FrameInitError::Overflow)?;
            remaining = remaining
                .checked_sub(chunk)
                .ok_or(FrameInitError::Overflow)?;
        }
    }
    if zones_written != zone_count || holds_written != zone_count {
        return Err(FrameInitError::Overflow);
    }
    // SAFETY: every element in both reserved header arrays was initialized above and neither
    // backing range can be reclaimed or aliased while the kernel is running.
    let (zones, segments) = unsafe {
        (
            core::slice::from_raw_parts_mut(zones_ptr, zone_count),
            core::slice::from_raw_parts_mut(holds_ptr, zone_count),
        )
    };
    let mut pool = FramePool::new(zones).map_err(|_| FrameInitError::Overflow)?;
    for index in 0..runs.len() {
        if let Some(managed) = plan::managed_run(planned, runs, index)
            && managed.reserved
        {
            pool.reserve_range(managed.base_frame, managed.frame_count)
                .map_err(|_| FrameInitError::Overflow)?;
        }
    }
    let holds = HoldTable::new(segments).map_err(|_| FrameInitError::Overflow)?;
    Ok((pool, holds))
}
