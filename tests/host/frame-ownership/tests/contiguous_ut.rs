// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Bounded replay of the contiguous-range return regression with caching enabled.

use raven_frame_ownership::facade;
use std::alloc::{Layout, alloc_zeroed};

const PAGE: u64 = 4096;
const ARENA_BYTES: usize = 32 * 1024 * 1024;

#[test]
fn contiguous_range_is_immediately_reusable_with_caching_enabled() {
    let layout = Layout::from_size_align(ARENA_BYTES, PAGE as usize).expect("arena layout");
    // SAFETY: the aligned zeroed arena lives for the test process lifetime.
    let arena = unsafe { alloc_zeroed(layout) };
    assert!(!arena.is_null(), "arena allocation");
    let hhdm = arena as u64;
    facade::init(hhdm, 0, ARENA_BYTES as u64).expect("frame allocator init");

    // Reviewer's exact sequence: allocate 16 contiguous frames, release all 16, and repeat the
    // identical allocation without manually draining any cache or magazine.
    let first = facade::alloc_contiguous_range(16, 1, 1024, 1040)
        .expect("initial 16-frame contiguous allocation");
    assert_eq!(first.0, 1024 * PAGE);
    assert_eq!(facade::free_range(first.0, 16 * PAGE), 16);
    let second = facade::alloc_contiguous_range(16, 1, 1024, 1040);
    assert_eq!(
        second,
        Some(first),
        "identical contiguous allocation must succeed with caching enabled"
    );

    // Bounded replay plus duplicate rejection across the range/pool and ordinary/cache
    // inventory boundaries.
    let mut current = second.expect("reused run");
    for _ in 0..3 {
        assert_eq!(facade::free_range(current.0, 16 * PAGE), 16);
        assert_eq!(
            facade::free_range(current.0, 16 * PAGE),
            0,
            "duplicate range return must be rejected"
        );
        let next = facade::alloc_contiguous_range(16, 1, 1024, 1040)
            .expect("contiguous replay allocation");
        assert_eq!(next, current);
        current = next;
    }
    assert_eq!(facade::free_range(current.0, 16 * PAGE), 16);

    let ordinary = facade::alloc_frame().expect("ordinary frame");
    facade::free_frame(ordinary).expect("ordinary cached return");
    assert_eq!(
        facade::free_range(ordinary.0, PAGE),
        0,
        "range return must reject a frame held in cache inventory"
    );
}
