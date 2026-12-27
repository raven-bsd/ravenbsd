// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the multi-buddy frame pool.

use super::*;
use crate::{Block, FrameCache};

const ORDERS: usize = 8;
const MAX_ZONE: u64 = 1 << (ORDERS - 1);

fn with_pool<R>(
    specs: &[(u64, u64)],
    test: impl FnOnce(&mut FramePool<'static, ORDERS>) -> R,
) -> R {
    let blocks: Vec<&'static mut [Block]> = specs
        .iter()
        .map(|(_, frames)| Box::leak(vec![Block::empty(); *frames as usize].into_boxed_slice()))
        .collect();
    let zones: Vec<BuddyAllocator<'static, ORDERS, NoPager>> = specs
        .iter()
        .zip(blocks)
        .map(|((base, frames), blocks)| {
            BuddyAllocator::with_pager(blocks, *base, *frames, NoPager).expect("buddy")
        })
        .collect();
    let zones = Box::leak(zones.into_boxed_slice());
    let mut pool = FramePool::new(zones).expect("pool");
    test(&mut pool)
}

#[test]
fn allocation_release_and_conservation_across_discontiguous_zones() {
    with_pool(&[(10, 8), (100, 8)], |pool| {
        assert_eq!(pool.zone_count(), 2);
        assert_eq!(pool.zone_bounds(0), Some((10, 18)));
        assert_eq!(pool.zone_bounds(1), Some((100, 108)));
        let mut live = Vec::new();
        for _ in 0..16 {
            let frame = pool.alloc_frame().expect("frame");
            assert!(!live.contains(&frame));
            assert!((10..18).contains(&frame) || (100..108).contains(&frame));
            live.push(frame);
        }
        assert_eq!(pool.alloc_frame(), Err(BuddyError::OutOfFrames));
        assert_eq!(pool.free_frames(), 0);
        for frame in &live {
            pool.free_frame(*frame).expect("free");
        }
        let stats = pool.stats();
        assert_eq!(stats.total, 16);
        assert_eq!(stats.free, 16);
        assert_eq!(stats.reserved, 0);
        assert_eq!(stats.lowest_frame, Some(10));
        assert_eq!(stats.highest_frame, Some(107));

        let again = pool.alloc_frame().expect("recovered frame");
        assert!(live.contains(&again));
        pool.free_frame(again).expect("free recovered");
    });
}

#[test]
fn exhausted_zone_is_skipped_and_revisited_after_free() {
    with_pool(&[(20, 4), (80, 4)], |pool| {
        let mut first_zone = Vec::new();
        while let Some(frame) = (20..24).find(|frame| pool.state(*frame) == Some(FrameState::Free))
        {
            pool.alloc_frame().expect("alloc");
            first_zone.push(frame);
        }
        assert_eq!(pool.stats().free, 4);
        assert_eq!(pool.state(20), Some(FrameState::Allocated));
        pool.free_frame(21).expect("free one");
        assert_eq!(pool.alloc_frame(), Ok(21));
        assert_eq!(pool.state(21), Some(FrameState::Allocated));
        for frame in 20..24 {
            if pool.state(frame) == Some(FrameState::Allocated) {
                pool.free_frame(frame).expect("free");
            }
        }
        assert_eq!(pool.stats().free, 8);
    });
}

#[test]
fn reservation_is_never_allocated_and_release_restores_it() {
    with_pool(&[(30, 8), (90, 8)], |pool| {
        pool.reserve_range(30, 4).expect("reserve");
        assert_eq!(pool.stats().reserved, 4);
        assert_eq!(pool.state(30), Some(FrameState::Reserved));
        for _ in 0..12 {
            let frame = pool.alloc_frame().expect("alloc");
            assert!(!(30..34).contains(&frame));
        }
        assert_eq!(pool.alloc_frame(), Err(BuddyError::OutOfFrames));
        for frame in 30..34 {
            pool.release_frame(frame).expect("release reserved");
        }
        assert_eq!(pool.stats().reserved, 0);
        assert_eq!(pool.state(30), Some(FrameState::Free));
        assert_eq!(pool.alloc_frame(), Ok(30));
    });
}

#[test]
fn contiguous_allocation_crosses_adjacent_buddy_boundaries() {
    with_pool(&[(0, 8), (8, 8), (32, 8)], |pool| {
        assert_eq!(pool.alloc_contiguous_range(12, 1, 0, 16), Ok(0));
        for frame in 0..12 {
            assert_eq!(pool.state(frame), Some(FrameState::Allocated));
        }
        for frame in 0..12 {
            pool.free_frame(frame).expect("free contiguous");
        }
        assert_eq!(pool.state(0), Some(FrameState::Free));

        assert_eq!(
            pool.alloc_contiguous_range(u64::MAX, 1, 0, 16),
            Err(BuddyError::OutOfFrames)
        );
    });
}

#[test]
fn contiguous_alignment_is_absolute_across_a_boundary() {
    with_pool(&[(1, 4), (5, 4)], |pool| {
        assert_eq!(pool.alloc_contiguous_range(2, 4, 0, 9), Ok(4));
        assert_eq!(pool.state(4), Some(FrameState::Allocated));
        assert_eq!(pool.state(5), Some(FrameState::Allocated));
        pool.free_frame(4).expect("free 4");
        pool.free_frame(5).expect("free 5");
        assert_eq!(pool.state(4), Some(FrameState::Free));
    });
}

#[test]
fn contiguous_allocation_rejects_holes_and_rolls_back_partial_runs() {
    with_pool(&[(0, 4), (8, 4)], |pool| {
        assert_eq!(
            pool.alloc_contiguous_range(8, 1, 0, 12),
            Err(BuddyError::OutOfFrames)
        );
        assert_eq!(pool.state(0), Some(FrameState::Free));
        assert_eq!(pool.state(8), Some(FrameState::Free));
    });

    with_pool(&[(0, 8), (8, 8)], |pool| {
        pool.reserve_range(4, 1).expect("reserve obstacle");
        pool.reserve_range(10, 1).expect("reserve second obstacle");
        assert_eq!(
            pool.alloc_contiguous_range(8, 1, 0, 16),
            Err(BuddyError::OutOfFrames)
        );
        for frame in 0..8 {
            if frame != 4 {
                assert_eq!(pool.state(frame), Some(FrameState::Free));
            }
        }
        for frame in 8..10 {
            assert_eq!(pool.state(frame), Some(FrameState::Free));
        }
        let stats = pool.stats();
        assert_eq!(stats.free, 14);
        assert_eq!(stats.reserved, 2);
        assert_eq!(stats.free + stats.reserved, stats.total);

        let mut seen = Vec::new();
        for _ in 0..14 {
            let frame = pool.alloc_frame().expect("remaining free frame");
            assert!(!seen.contains(&frame));
            assert_ne!(frame, 4);
            assert_ne!(frame, 10);
            seen.push(frame);
        }
        assert_eq!(pool.alloc_frame(), Err(BuddyError::OutOfFrames));
    });
}

#[test]
fn per_cpu_cache_allocates_and_drains_across_buddy_instances() {
    with_pool(&[(20, 8), (80, 8)], |pool| {
        let mut cache: FrameCache<2, 16, 8> = FrameCache::new(2, 4, 8, 4, 4);
        let mut live = Vec::new();
        for _ in 0..16 {
            let frame = cache.alloc(pool, 0).expect("cached frame");
            assert!(!live.contains(&frame));
            live.push(frame);
        }
        assert_eq!(cache.alloc(pool, 0), Err(BuddyError::OutOfFrames));
        for frame in live {
            cache.free(pool, 0, frame);
        }
        for cpu in 0..2 {
            cache.drain(pool, cpu);
        }
        assert_eq!(pool.stats().free, 16);
        assert_eq!(pool.stats().reserved, 0);
    });
}

#[test]
fn invalid_pool_inputs_and_contiguous_arguments_are_rejected() {
    with_pool(&[(10, 8)], |pool| {
        assert_eq!(pool.state(9), None);
        assert_eq!(pool.state(18), None);
        assert_eq!(pool.free_frame(9), Err(BuddyError::OutOfRange));
        assert_eq!(pool.release_frame(18), Err(BuddyError::OutOfRange));
        assert_eq!(
            pool.alloc_contiguous_range(0, 1, 0, 100),
            Err(BuddyError::ZeroSize)
        );
        assert_eq!(
            pool.alloc_contiguous_range(1, 3, 0, 100),
            Err(BuddyError::Misaligned)
        );
        assert_eq!(pool.reserve_range(10, 0), Err(BuddyError::ZeroSize));
        let frame = pool.alloc_frame().expect("frame");
        pool.free_frame(frame).expect("free");
        assert_eq!(pool.free_frame(10), Err(BuddyError::DoubleFree));
    });

    let mut overlapping = [Block::empty(); 8];
    let mut second = [Block::empty(); 8];
    let first = BuddyAllocator::<ORDERS, NoPager>::with_pager(&mut overlapping, 10, 8, NoPager)
        .expect("first");
    let duplicate =
        BuddyAllocator::<ORDERS, NoPager>::with_pager(&mut second, 12, 2, NoPager).expect("second");
    let mut zones = [first, duplicate];
    assert_eq!(
        FramePool::new(&mut zones).err(),
        Some(BuddyError::OutOfRange)
    );
    let _ = MAX_ZONE;
}
