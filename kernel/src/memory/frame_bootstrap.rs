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
    let mut header_pointer: Option<*mut u8> = None;
    let mut zones_pointer: Option<*mut Buddy<'static>> = None;
    let mut holds_pointer: Option<*mut HoldSegment<'static>> = None;
    let mut zones_written = 0usize;
    let mut holds_written = 0usize;
    let mut pending_descriptor: Option<(u64, u64, u64)> = None;
    let mut placement_valid = true;

    let summary = plan::walk_metadata_layout::<ORDERS>(
        runs,
        planned.metadata_frames,
        planned.zone_max_frames,
        |allocation| match allocation.kind {
            plan::MetadataKind::Header => {
                if allocation.bytes != planned.header_bytes || allocation.frame_count != 0 {
                    placement_valid = false;
                    return false;
                }
                let header_ptr = match hhdm_pointer(hhdm, allocation.physical) {
                    Ok(pointer) => pointer,
                    Err(_) => {
                        placement_valid = false;
                        return false;
                    }
                };
                // The header offset was validated against the same zone count and stays inside
                // the single allocation emitted by the shared layout walk.
                let holds_ptr = header_ptr
                    .wrapping_add(hold_offset)
                    .cast::<HoldSegment<'static>>();
                header_pointer = Some(header_ptr);
                zones_pointer = Some(header_ptr.cast::<Buddy<'static>>());
                holds_pointer = Some(holds_ptr);
                true
            }
            plan::MetadataKind::Descriptors => {
                if pending_descriptor.is_some()
                    || allocation.frame_count == 0
                    || allocation.bytes
                        != allocation
                            .frame_count
                            .saturating_mul(core::mem::size_of::<Block>() as u64)
                {
                    placement_valid = false;
                    return false;
                }
                pending_descriptor = Some((
                    allocation.physical,
                    allocation.base_frame,
                    allocation.frame_count,
                ));
                true
            }
            plan::MetadataKind::Holds => {
                let Some((descriptor_physical, base, chunk)) = pending_descriptor.take() else {
                    placement_valid = false;
                    return false;
                };
                if allocation.frame_count != chunk
                    || allocation.base_frame != base
                    || allocation.bytes != chunk.saturating_mul(plan::hold_bytes_per_frame())
                    || zones_written >= zone_count
                    || holds_written >= zone_count
                {
                    placement_valid = false;
                    return false;
                }
                let Ok(chunk_len) = usize::try_from(chunk) else {
                    placement_valid = false;
                    return false;
                };
                let (Some(header_ptr), Some(zones_ptr), Some(holds_ptr)) =
                    (header_pointer, zones_pointer, holds_pointer)
                else {
                    placement_valid = false;
                    return false;
                };
                let Ok(block_ptr) =
                    hhdm_pointer(hhdm, descriptor_physical).map(|p| p.cast::<Block>())
                else {
                    placement_valid = false;
                    return false;
                };
                let Ok(holds_bytes_ptr) = hhdm_pointer(hhdm, allocation.physical) else {
                    placement_valid = false;
                    return false;
                };
                let holds_ptr_u16 = holds_bytes_ptr.cast::<u16>();
                // SAFETY: the combined hold allocation reserves two u16 counters followed by the
                // per-frame table-state byte; the offset stays inside it.
                let tables_ptr = unsafe {
                    holds_bytes_ptr.add(chunk_len.saturating_mul(2 * core::mem::size_of::<u16>()))
                };
                // SAFETY: the shared layout cursor placed every range inside reserved metadata
                // tails; this visitor initializes each descriptor and counter/state byte once
                // before exposing typed slices.
                unsafe {
                    for descriptor in 0..chunk_len {
                        block_ptr.add(descriptor).write(Block::zeroed());
                    }
                    core::ptr::write_bytes(holds_ptr_u16, 0, chunk_len * 2);
                    core::ptr::write_bytes(tables_ptr, 0, chunk_len);
                }
                // SAFETY: descriptor, pin, share and table-state ranges are disjoint,
                // initialized allocations within this zone's reserved metadata backing.
                let (block_chunk, pin_chunk, share_chunk, table_chunk) = unsafe {
                    (
                        core::slice::from_raw_parts_mut(block_ptr, chunk_len),
                        core::slice::from_raw_parts_mut(holds_ptr_u16, chunk_len),
                        core::slice::from_raw_parts_mut(holds_ptr_u16.add(chunk_len), chunk_len),
                        core::slice::from_raw_parts_mut(tables_ptr.cast::<u8>(), chunk_len),
                    )
                };
                let Ok(buddy) = Buddy::with_pager(block_chunk, base, chunk, NoPager) else {
                    placement_valid = false;
                    return false;
                };
                let segment = HoldSegment {
                    base_frame: base,
                    frame_count: chunk,
                    pins: pin_chunk,
                    shares: share_chunk,
                    tables: table_chunk,
                };
                // SAFETY: `zones_written` and `holds_written` are bounded by the reserved
                // header capacity computed from `zone_count`, and each slot is written once.
                unsafe {
                    zones_ptr.add(zones_written).write(buddy);
                    holds_ptr.add(holds_written).write(segment);
                }
                zones_written += 1;
                holds_written += 1;
                let _ = header_ptr;
                true
            }
        },
    )
    .ok_or(FrameInitError::NoMetadataSpace)?;
    if !placement_valid
        || pending_descriptor.is_some()
        || summary.managed != planned.managed_frames
        || summary.reserved != planned.reserved_frames
        || summary.zones != planned.zone_count
        || summary.header_bytes != planned.header_bytes
        || summary.lowest != planned.lowest_managed_frame
        || summary.highest != planned.highest_managed_frame
        || zones_written != zone_count
        || holds_written != zone_count
    {
        return Err(FrameInitError::Overflow);
    }
    let (Some(zones_ptr), Some(holds_ptr)) = (zones_pointer, holds_pointer) else {
        return Err(FrameInitError::Overflow);
    };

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
