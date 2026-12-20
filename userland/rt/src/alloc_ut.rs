// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! K434 allocator reuse tests.
//!
//! The SSH soak grew vfsd by exactly 20 user chunks per session because a small
//! allocation could consume an entire freed 64 KiB block and the tail was never
//! returned to any free list. These tests pin the reuse contract with a counting
//! page source: a repeated mixed-size pattern must not map a chunk per cycle.

use alloc_crate::alloc::GlobalAlloc;
use alloc_crate::boxed::Box;
use alloc_crate::sync::Arc;
use alloc_crate::vec::Vec;
use core::alloc::Layout;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::{Allocator, PageSource};

struct CountingSource {
    mapped: Arc<AtomicUsize>,
    chunks: Vec<Box<[u8]>>,
    max_maps: usize,
}

impl PageSource for CountingSource {
    fn map(&mut self, len: usize) -> Option<*mut u8> {
        if self.chunks.len() >= self.max_maps {
            return None;
        }
        let mut chunk = alloc_crate::vec![0u8; len + 4095].into_boxed_slice();
        let base = chunk.as_mut_ptr() as usize;
        let pointer = (base + 4095) & !4095;
        self.chunks.push(chunk);
        self.mapped.fetch_add(len, Ordering::Relaxed);
        Some(pointer as *mut u8)
    }

    fn unmap(&mut self, pointer: *mut u8, len: usize) {
        let index = self
            .chunks
            .iter()
            .position(|chunk| ((chunk.as_ptr() as usize + 4095) & !4095) == pointer as usize)
            .expect("unmap must return a whole mapping exactly once");
        let chunk = self.chunks.swap_remove(index);
        assert_eq!(chunk.len(), len + 4095);
    }
}

fn with_allocator<T>(body: impl FnOnce(&Allocator<CountingSource>, &Arc<AtomicUsize>) -> T) -> T {
    let mapped = Arc::new(AtomicUsize::new(0));
    let allocator = Allocator::new(CountingSource {
        mapped: Arc::clone(&mapped),
        chunks: Vec::new(),
        max_maps: usize::MAX,
    });
    body(&allocator, &mapped)
}

#[test]
fn parallel_buffers_release_excess_mappings_and_reuse_one() {
    with_allocator(|allocator, mapped| {
        let buffer = Layout::from_size_align(65536, 1).unwrap();
        let small = Layout::from_size_align(64, 16).unwrap();
        let active = || allocator.with_state(|_, source| source.chunks.len());
        let held = test_alloc(allocator, small);
        test_write(held, 99, small.size());
        let buffers = [0, 1, 2].map(|i| {
            let p = test_alloc(allocator, buffer);
            assert!(!p.is_null());
            test_write(p, i, buffer.size());
            p
        });
        for i in [1, 0, 2] {
            let p = buffers[i];
            assert_eq!(test_read(p, buffer.size() - 1), i as u8);
            test_dealloc(allocator, p, buffer);
        }
        assert_eq!(active(), 2, "held page and one reusable buffer");
        assert_eq!(mapped.load(Ordering::Relaxed), 4096 + 3 * 65536);
        allocator.with_state(|_, source| source.max_maps = 2);
        let first = test_alloc(allocator, buffer);
        assert!(!first.is_null());
        assert!(test_alloc(allocator, buffer).is_null());
        test_dealloc(allocator, first, buffer);
        assert_eq!(test_read(held, 63), 99);
        test_dealloc(allocator, held, small);
    });
}

#[test]
fn oversized_mapping_is_page_rounded_and_released() {
    with_allocator(|allocator, mapped| {
        let large = Layout::from_size_align(65537, 4096).unwrap();
        let p = test_alloc(allocator, large);
        assert!(!p.is_null());
        assert_eq!(p as usize % 4096, 0);
        test_write(p, 0x55, large.size());
        test_dealloc(allocator, p, large);
        assert_eq!(mapped.load(Ordering::Relaxed), 17 * 4096);
        assert_eq!(allocator.with_state(|_, source| source.chunks.len()), 0);
    });
}

#[test]
fn failed_growth_does_not_allocate_salvaged_tail_twice() {
    with_allocator(|allocator, mapped| {
        allocator.with_state(|_, source| source.max_maps = 1);
        let small = Layout::from_size_align(16, 16).unwrap();
        let large = Layout::from_size_align(8192, 16).unwrap();
        let tail = Layout::from_size_align(4080, 16).unwrap();
        let first = test_alloc(allocator, small);
        assert!(!first.is_null());
        assert!(test_alloc(allocator, large).is_null());
        let rest = test_alloc(allocator, tail);
        assert!(!rest.is_null());
        test_write(rest, 0x5a, tail.size());
        let exhausted = test_alloc(allocator, small);
        assert!(
            exhausted.is_null(),
            "exhausted page returned another live block: tail={rest:p}, extra={exhausted:p}"
        );
        assert_eq!(mapped.load(Ordering::Relaxed), 4096);
        for index in 0..tail.size() {
            assert_eq!(test_read(rest, index), 0x5a);
        }
        test_dealloc(allocator, rest, tail);
        test_dealloc(allocator, first, small);
        let whole = Layout::from_size_align(4096, 16).unwrap();
        let recovered = test_alloc(allocator, whole);
        assert_eq!(recovered, first);
        test_dealloc(allocator, recovered, whole);
    });
}

#[test]
fn sub_header_allocations_are_reused_without_mapping_more_pages() {
    with_allocator(|allocator, mapped| {
        let layouts = [(1, 1), (4, 4), (5, 1), (8, 8)]
            .map(|(size, align)| Layout::from_size_align(size, align).unwrap());
        for cycle in 0..1024 {
            // SAFETY: every live pointer is returned once with its original layout.
            unsafe {
                let pointers = layouts.map(|layout| allocator.alloc(layout));
                for (pointer, layout) in pointers.into_iter().zip(layouts) {
                    assert!(!pointer.is_null(), "cycle {cycle}");
                    allocator.dealloc(pointer, layout);
                }
            }
        }
        assert_eq!(mapped.load(Ordering::Relaxed), 4096);
    });
}

#[test]
fn mixed_size_churn_does_not_map_a_chunk_per_cycle() {
    with_allocator(|allocator, mapped| {
        let small = Layout::from_size_align(32, 8).unwrap();
        let large = Layout::from_size_align(64 * 1024, 8).unwrap();
        // SAFETY: `allocator` is live and every pointer is handed back with the same layout.
        unsafe {
            let first = allocator.alloc(large);
            assert!(!first.is_null());
            allocator.dealloc(first, large);
            let baseline = mapped.load(Ordering::Relaxed);
            for cycle in 0..64 {
                let small_pointer = allocator.alloc(small);
                let large_pointer = allocator.alloc(large);
                assert!(!small_pointer.is_null(), "small allocation {cycle}");
                assert!(!large_pointer.is_null(), "large allocation {cycle}");
                allocator.dealloc(small_pointer, small);
                allocator.dealloc(large_pointer, large);
            }
            let grown = mapped.load(Ordering::Relaxed).saturating_sub(baseline);
            assert!(
                grown <= 2 * 80 * 1024,
                "allocator mapped {grown} extra bytes over 64 mixed cycles"
            );
        }
    });
}

fn allocator() -> Allocator<CountingSource> {
    Allocator::new(CountingSource {
        mapped: Arc::new(AtomicUsize::new(0)),
        chunks: Vec::new(),
        max_maps: usize::MAX,
    })
}

fn test_alloc(allocator: &Allocator<CountingSource>, layout: Layout) -> *mut u8 {
    // SAFETY: `layout` is a valid layout and the allocator outlives the allocation.
    unsafe { allocator.alloc(layout) }
}

fn test_dealloc(allocator: &Allocator<CountingSource>, pointer: *mut u8, layout: Layout) {
    // SAFETY: `pointer` came from `test_alloc` with the same layout and is still live.
    unsafe { allocator.dealloc(pointer, layout) }
}

fn test_write(pointer: *mut u8, byte: u8, len: usize) {
    // SAFETY: the caller passes a live allocation of at least `len` bytes.
    unsafe { pointer.write_bytes(byte, len) }
}

fn test_read(pointer: *const u8, index: usize) -> u8 {
    // SAFETY: the caller passes a live allocation with `index` in bounds.
    unsafe { *pointer.add(index) }
}

#[test]
fn basic_alignment_and_size() {
    let allocator = allocator();
    let layout = Layout::from_size_align(100, 16).unwrap();
    let pointer = test_alloc(&allocator, layout);
    assert!(!pointer.is_null());
    assert!((pointer as usize).is_multiple_of(16));
    test_write(pointer, 0xAA, 100);
    test_dealloc(&allocator, pointer, layout);
}

#[test]
fn alignment_one() {
    let allocator = allocator();
    let layout = Layout::from_size_align(1, 1).unwrap();
    let pointer = test_alloc(&allocator, layout);
    assert!(!pointer.is_null());
    test_dealloc(&allocator, pointer, layout);
}

#[test]
fn alignment_64() {
    let allocator = allocator();
    let layout = Layout::from_size_align(33, 64).unwrap();
    let pointer = test_alloc(&allocator, layout);
    assert!((pointer as usize).is_multiple_of(64));
    test_dealloc(&allocator, pointer, layout);
}

#[test]
fn alignment_beyond_page_size() {
    let allocator = allocator();
    let layout = Layout::from_size_align(33, 8192).unwrap();
    let pointer = test_alloc(&allocator, layout);
    assert!(!pointer.is_null());
    assert!((pointer as usize).is_multiple_of(8192));
    test_dealloc(&allocator, pointer, layout);
}

#[test]
fn free_list_reuses_exact_block() {
    let allocator = allocator();
    let layout = Layout::from_size_align(32, 8).unwrap();
    let first = test_alloc(&allocator, layout);
    test_dealloc(&allocator, first, layout);
    let second = test_alloc(&allocator, layout);
    assert_eq!(first, second);
    test_dealloc(&allocator, second, layout);
}

#[test]
fn large_allocation_gets_another_chunk() {
    let allocator = allocator();
    let layout = Layout::from_size_align(8192, 8).unwrap();
    let pointer = test_alloc(&allocator, layout);
    assert!(!pointer.is_null());
    test_write(pointer, 0x55, 8192);
    test_dealloc(&allocator, pointer, layout);
}

#[test]
fn zero_size_returns_writable_pointer() {
    let allocator = allocator();
    let layout = Layout::from_size_align(0, 1).unwrap();
    let pointer = test_alloc(&allocator, layout);
    assert!(!pointer.is_null());
    test_dealloc(&allocator, pointer, layout);
}

#[test]
fn multiple_allocations_do_not_overlap() {
    let allocator = allocator();
    let layout = Layout::from_size_align(48, 8).unwrap();
    let first = test_alloc(&allocator, layout);
    let second = test_alloc(&allocator, layout);
    assert_ne!(first, second);
    assert!((first as usize + 48 <= second as usize) || (second as usize + 48 <= first as usize));
    test_dealloc(&allocator, first, layout);
    test_dealloc(&allocator, second, layout);
}

#[test]
fn free_list_handles_multiple_blocks() {
    let allocator = allocator();
    let layout = Layout::from_size_align(24, 8).unwrap();
    let first = test_alloc(&allocator, layout);
    let second = test_alloc(&allocator, layout);
    test_dealloc(&allocator, first, layout);
    test_dealloc(&allocator, second, layout);
    let a = test_alloc(&allocator, layout);
    let b = test_alloc(&allocator, layout);
    assert!(
        a == second || a == first,
        "a={a:p} first={first:p} second={second:p}"
    );
    assert!(
        b == second || b == first,
        "b={b:p} first={first:p} second={second:p}"
    );
    assert_ne!(a, b);
}

#[test]
fn writes_are_visible() {
    let allocator = allocator();
    let layout = Layout::from_size_align(16, 8).unwrap();
    let pointer = test_alloc(&allocator, layout);
    test_write(pointer, 0x5A, 16);
    for index in 0..16 {
        assert_eq!(test_read(pointer, index), 0x5A);
    }
    test_dealloc(&allocator, pointer, layout);
}

#[test]
fn allocation_after_dealloc_can_reuse_chunk() {
    let allocator = allocator();
    let layout = Layout::from_size_align(32, 8).unwrap();
    let pointer = test_alloc(&allocator, layout);
    test_dealloc(&allocator, pointer, layout);
    let again = test_alloc(&allocator, layout);
    assert_eq!(pointer, again);
    test_dealloc(&allocator, again, layout);
}
