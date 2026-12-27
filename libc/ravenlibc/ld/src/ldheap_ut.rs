// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

/// A synthetic page-aligned address space that records every mapping request.
struct Mappings {
    next: usize,
    lengths: Vec<usize>,
    fail_next: bool,
    fail_all: bool,
}

impl Mappings {
    fn new() -> Self {
        Self {
            next: 0x10_0000,
            lengths: Vec::new(),
            fail_next: false,
            fail_all: false,
        }
    }

    fn map(&mut self, len: usize) -> Option<usize> {
        self.lengths.push(len);
        if self.fail_all || self.fail_next {
            self.fail_next = false;
            return None;
        }
        let base = self.next;
        self.next = self.next.checked_add(len)?;
        Some(base)
    }
}

fn layout(size: usize, align: usize) -> Layout {
    Layout::from_size_align(size, align).expect("layout")
}

fn alloc(heap: &mut LdHeap, mappings: &mut Mappings, size: usize, align: usize) -> Option<usize> {
    heap.alloc(layout(size, align), |len| mappings.map(len))
}

#[test]
fn the_first_small_allocation_maps_one_16k_page_chunk() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    let address = alloc(&mut heap, &mut mappings, 16, 16).expect("allocation");
    assert_eq!(address % 16, 0);
    assert_eq!(mappings.lengths, [INITIAL_CHUNK]);
    assert_eq!(heap.chunk_count(), 1);
    assert_eq!(heap.map_calls(), 1);
    assert_eq!(heap.mapped_bytes(), INITIAL_CHUNK);
}

#[test]
fn small_allocations_share_the_initial_chunk() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    let mut previous = None;
    for _ in 0..64 {
        let address = alloc(&mut heap, &mut mappings, 256, 16).expect("allocation");
        assert_eq!(address % 16, 0);
        if let Some(previous) = previous {
            assert_eq!(address, previous + 256);
        }
        previous = Some(address);
    }
    assert_eq!(mappings.lengths, [INITIAL_CHUNK]);
    assert_eq!(heap.map_calls(), 1);
}

#[test]
fn chunks_grow_geometrically_when_the_current_chunk_fills() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    let first = alloc(&mut heap, &mut mappings, INITIAL_CHUNK, 16).expect("first chunk");
    let second = alloc(&mut heap, &mut mappings, 1, 16).expect("second chunk");
    assert_ne!(first, second);
    let second_chunk = 2 * INITIAL_CHUNK;
    // One byte is used, the next aligned start is 16, leaving 32752 bytes in the chunk.
    let third = alloc(&mut heap, &mut mappings, second_chunk - 16, 16).expect("second fill");
    assert_eq!(third, second + 16);
    let fourth = alloc(&mut heap, &mut mappings, 1, 16).expect("third chunk");
    assert_eq!(fourth, second + second_chunk);
    assert_eq!(
        mappings.lengths,
        [INITIAL_CHUNK, second_chunk, 2 * second_chunk]
    );
    assert_eq!(heap.chunk_count(), 3);
    assert_eq!(heap.map_calls(), 3);
    assert_eq!(
        heap.mapped_bytes(),
        INITIAL_CHUNK + second_chunk + 2 * second_chunk
    );
}

#[test]
fn a_large_request_maps_only_the_pages_it_needs() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    let address = alloc(&mut heap, &mut mappings, 20_000, 16).expect("large allocation");
    assert_eq!(address % PAGE, 0);
    assert_eq!(mappings.lengths, [20_480]);
    assert_eq!(heap.mapped_bytes(), 20_480);
    // The large request does not force the next regular chunk to double to its size.
    let _tail = alloc(&mut heap, &mut mappings, 480, 16).expect("tail");
    let _next = alloc(&mut heap, &mut mappings, 1, 16).expect("next chunk");
    assert_eq!(mappings.lengths, [20_480, INITIAL_CHUNK]);
}

#[test]
fn regular_chunks_stop_growing_at_64k() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    // Consume the first three regular chunks completely.
    alloc(&mut heap, &mut mappings, INITIAL_CHUNK, 16).expect("first");
    alloc(&mut heap, &mut mappings, 2 * INITIAL_CHUNK, 16).expect("second");
    alloc(&mut heap, &mut mappings, MAX_REGULAR_CHUNK, 16).expect("third");
    alloc(&mut heap, &mut mappings, 1, 16).expect("fourth");
    alloc(&mut heap, &mut mappings, MAX_REGULAR_CHUNK - 16, 16).expect("fourth fill");
    alloc(&mut heap, &mut mappings, 1, 16).expect("fifth");
    let expected = [
        INITIAL_CHUNK,
        2 * INITIAL_CHUNK,
        MAX_REGULAR_CHUNK,
        MAX_REGULAR_CHUNK,
        MAX_REGULAR_CHUNK,
    ];
    assert_eq!(mappings.lengths, expected);
    assert_eq!(heap.chunk_count(), 5);
    assert_eq!(heap.map_calls(), 5);
    assert_eq!(heap.mapped_bytes(), expected.iter().sum::<usize>());
}

#[test]
fn a_large_request_does_not_advance_the_regular_growth_schedule() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    let size = 1 << 20;
    alloc(&mut heap, &mut mappings, size, 16).expect("large");
    // The large chunk is exactly full, so the next allocation maps the initial regular chunk.
    alloc(&mut heap, &mut mappings, 1, 16).expect("small");
    assert_eq!(mappings.lengths, [size, INITIAL_CHUNK]);
    // Filling that regular chunk advances the regular schedule to 32 KiB.
    alloc(&mut heap, &mut mappings, INITIAL_CHUNK - 16, 16).expect("small fill");
    alloc(&mut heap, &mut mappings, 1, 16).expect("next regular");
    assert_eq!(mappings.lengths, [size, INITIAL_CHUNK, 2 * INITIAL_CHUNK]);
}

#[test]
fn a_very_large_request_does_not_leave_a_page_of_slack() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    let size = 1 << 20;
    let address = alloc(&mut heap, &mut mappings, size, 16).expect("one MiB");
    assert_eq!(address % PAGE, 0);
    assert_eq!(mappings.lengths, [size]);
    assert_eq!(heap.mapped_bytes(), size);
}

#[test]
fn alignment_above_a_page_reserves_the_worst_case_offset() {
    let mut heap = LdHeap::new();
    let mut lengths = Vec::new();
    let address = heap
        .alloc(layout(1, 16 * 1024), |len| {
            lengths.push(len);
            // A page-aligned base one page past an alignment boundary forces the maximum offset.
            Some(0x10_1000)
        })
        .expect("aligned allocation");
    assert_eq!(lengths, [16 * 1024]);
    assert_eq!(address, 0x10_4000);
    assert_eq!(address % (16 * 1024), 0);
}

#[test]
fn allocations_can_use_the_space_after_an_aligned_start() {
    let mut heap = LdHeap::new();
    let mut lengths = Vec::new();
    let first = heap
        .alloc(layout(1, 16 * 1024), |len| {
            lengths.push(len);
            Some(0x10_1000)
        })
        .expect("aligned allocation");
    assert_eq!(first, 0x10_4000);
    // Capacity after the 0xF000 offset is one page (4096 bytes). After the one-byte allocation
    // and 16-byte alignment, 4080 bytes remain.
    let second = heap
        .alloc(layout(4080, 16), |len| {
            lengths.push(len);
            Some(0x20_0000)
        })
        .expect("tail allocation");
    assert_eq!(lengths, [16 * 1024]);
    assert_eq!(second, first + 16);
}

#[test]
fn all_allocations_are_non_overlapping_and_keep_old_chunks_mapped() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    let mut ranges = Vec::new();
    for size in [15usize, 4097, 8192, 32_000, 1, 65_536, 17, 128] {
        let address = alloc(&mut heap, &mut mappings, size, 16).expect("allocation");
        ranges.push((address, size));
    }
    for (index, (address, size)) in ranges.iter().enumerate() {
        for (other, other_size) in ranges.iter().skip(index + 1) {
            assert!(
                address + size <= *other || other + other_size <= *address,
                "allocations overlap: {address:#x}+{size} and {other:#x}+{other_size}"
            );
        }
    }
    assert_eq!(mappings.lengths.len(), heap.chunk_count());
    assert_eq!(mappings.lengths.iter().sum::<usize>(), heap.mapped_bytes());
    assert_eq!(
        mappings.lengths.iter().sum::<usize>(),
        mappings.next - 0x10_0000
    );
}

#[test]
fn a_failed_mapping_leaves_the_heap_usable() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    let first = alloc(&mut heap, &mut mappings, INITIAL_CHUNK, 16).expect("first chunk");
    mappings.fail_next = true;
    assert!(alloc(&mut heap, &mut mappings, 1, 16).is_none());
    assert_eq!(heap.chunk_count(), 1);
    assert_eq!(heap.map_calls(), 2);
    assert_eq!(heap.mapped_bytes(), INITIAL_CHUNK);
    // The retry uses the same growth size and the old chunk is still valid.
    let second = alloc(&mut heap, &mut mappings, 1, 16).expect("retry");
    assert_ne!(second, first);
    assert_eq!(
        mappings.lengths,
        [INITIAL_CHUNK, 2 * INITIAL_CHUNK, 2 * INITIAL_CHUNK]
    );
    assert_eq!(heap.chunk_count(), 2);
    assert_eq!(heap.map_calls(), 3);
}

#[test]
fn zero_sized_allocations_still_yield_distinct_aligned_addresses() {
    let mut heap = LdHeap::new();
    let mut mappings = Mappings::new();
    let first = alloc(&mut heap, &mut mappings, 0, 16).expect("zero");
    let second = alloc(&mut heap, &mut mappings, 0, 16).expect("zero");
    assert_eq!(first % 16, 0);
    assert_eq!(second % 16, 0);
    assert_ne!(first, second);
    assert_eq!(mappings.lengths, [INITIAL_CHUNK]);
}

#[test]
fn impossible_alignment_overflow_fails_without_panicking() {
    let mut heap = LdHeap::new();
    let address = heap.alloc(layout(16, 64 * 1024), |_| Some(usize::MAX - 4095));
    assert!(address.is_none());
}

#[test]
fn impossible_request_overflow_is_reported_without_mapping() {
    let mut heap = LdHeap::new();
    let large = layout(isize::MAX as usize - 4095, PAGE);
    let mut called = false;
    let address = heap.alloc(large, |_| {
        called = true;
        None
    });
    assert!(address.is_none());
    assert!(
        called,
        "the failure should come from the backing map, not arithmetic panic"
    );
    assert_eq!(heap.chunk_count(), 0);
}

#[test]
fn the_default_heap_is_empty() {
    let heap = LdHeap::default();
    assert_eq!(heap.mapped_bytes(), 0);
    assert_eq!(heap.chunk_count(), 0);
    assert_eq!(heap.map_calls(), 0);
}
