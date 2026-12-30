// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Physical frame allocators.
//!
//! The bitmap allocator lives in [`imp`] so the kernel can compile the same source directly with
//! `#[path]` while this crate remains the host-testable API. The buddy/zone allocator in [`buddy`]
//! is the newer power-of-two core (A5a) that the kernel's per-CPU frame path will sit on.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

mod buddy;
mod cache;
mod hold;
mod imp;
mod plan;
mod pool;

pub use buddy::{Block, BuddyAllocator, BuddyError, BuddyStats, FrameState, NoPager, Pager};
pub use cache::{CpuFrameStats, FrameCache, FrameSource};
pub use hold::{
    HoldError, HoldSegment, HoldTable, PIN_COUNT_MASK, PIN_PENDING_FREE, PinBatch, TABLE_ADMITTED,
    TABLE_CONSTRUCTION, TABLE_DETACHED, TABLE_LIVE, TABLE_NORMAL, TABLE_RELEASING,
};
pub use imp::*;
pub use plan::{
    MAX_BACKING_RUNS, ManagedRun, MetadataCursor, PAGE_SIZE, Plan, PlanError, RegionClass, Run,
    align_up, append_run, backing_pages_for_run, chunk_count, chunk_frames,
    chunk_frames_with_limit, header_layout, managed_run, max_zone_frames, metadata_bytes_per_frame,
    plan, record_bytes,
};
pub use pool::{FramePool, PoolStats};
