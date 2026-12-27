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

// SAFETY: test source returns disjoint page-aligned Vec allocations that
// remain live until unmap; unmap does not re-enter the allocator and only
// aborts on allocator contract violations instead of unwinding.
unsafe impl PageSource for CountingSource {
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
        let Some(index) = self
            .chunks
            .iter()
            .position(|chunk| ((chunk.as_ptr() as usize + 4095) & !4095) == pointer as usize)
        else {
            std::process::abort();
        };
        let chunk = self.chunks.swap_remove(index);
        if chunk.len() != len + 4095 {
            std::process::abort();
        }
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
        // MEM-02 revised capacity contract: header 16 + payload 16 consumes 32
        // bytes, leaving 4,064 bytes for a 4,048-byte payload block.
        let tail = Layout::from_size_align(4048, 16).unwrap();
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
        let whole = Layout::from_size_align(4080, 16).unwrap();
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

fn test_alloc<S: PageSource + Send>(allocator: &Allocator<S>, layout: Layout) -> *mut u8 {
    // SAFETY: `layout` is a valid layout and the allocator outlives the allocation.
    unsafe { allocator.alloc(layout) }
}

fn test_dealloc<S: PageSource + Send>(allocator: &Allocator<S>, pointer: *mut u8, layout: Layout) {
    // SAFETY: `pointer` came from `test_alloc` with the same layout and is still live.
    unsafe { allocator.dealloc(pointer, layout) }
}

fn test_realloc<S: PageSource + Send>(
    allocator: &Allocator<S>,
    pointer: *mut u8,
    layout: Layout,
    new_size: usize,
) -> *mut u8 {
    // SAFETY: `pointer` is live with `layout`; the allocator either returns a live
    // replacement of at least `new_size` bytes or keeps the old allocation intact.
    unsafe { allocator.realloc(pointer, layout, new_size) }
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

#[test]
fn failed_map_retries_after_salvaging_tail() {
    // Showcase from the independent review: a freed block and the bump tail
    // merge into a full page during salvage. The allocator must retry the
    // free list before giving up when mapping another page is not possible.
    with_allocator(|allocator, mapped| {
        allocator.with_state(|_, source| source.max_maps = 1);
        let first = Layout::from_size_align(1024, 16).unwrap();
        let wanted = Layout::from_size_align(3520, 16).unwrap();
        let block = test_alloc(allocator, first);
        assert!(!block.is_null());
        test_write(block, 0x33, first.size());
        test_dealloc(allocator, block, first);
        let recovered = test_alloc(allocator, wanted);
        assert!(
            !recovered.is_null(),
            "3,520 bytes fit after salvaging the one-page tail"
        );
        assert_eq!(mapped.load(Ordering::Relaxed), 4096);
        test_write(recovered, 0x44, wanted.size());
        assert_eq!(test_read(recovered, 3519), 0x44);
        test_dealloc(allocator, recovered, wanted);
        assert_eq!(allocator.with_state(|_, source| source.chunks.len()), 1);
    });
}

#[test]
fn aligned_allocation_uses_interior_of_free_block() {
    // Showcase from the independent review: the freed middle block is based at
    // page+32 with MEM-02 tags, which is not 64-byte aligned, but an interior
    // block header at page+112 yields a 64-byte aligned payload at page+128.
    with_allocator(|allocator, mapped| {
        allocator.with_state(|_, source| source.max_maps = 1);
        let a_layout = Layout::from_size_align(16, 16).unwrap();
        let b_layout = Layout::from_size_align(512, 16).unwrap();
        let c_layout = Layout::from_size_align(3520, 16).unwrap();
        let aligned_layout = Layout::from_size_align(64, 64).unwrap();
        let a = test_alloc(allocator, a_layout);
        let b = test_alloc(allocator, b_layout);
        let c = test_alloc(allocator, c_layout);
        assert!(!a.is_null() && !b.is_null() && !c.is_null());
        test_write(a, 0xa1, a_layout.size());
        test_write(c, 0xc3, c_layout.size());
        test_dealloc(allocator, b, b_layout);
        let aligned = test_alloc(allocator, aligned_layout);
        assert!(
            !aligned.is_null(),
            "64-byte aligned allocation fits inside the 512-byte hole"
        );
        assert!((aligned as usize).is_multiple_of(64));
        assert!((aligned as usize) >= b as usize + 16);
        assert!((aligned as usize) + aligned_layout.size() <= b as usize + b_layout.size());
        test_write(aligned, 0x5a, aligned_layout.size());
        assert_eq!(mapped.load(Ordering::Relaxed), 4096);
        test_dealloc(allocator, aligned, aligned_layout);
        assert_eq!(test_read(a, 15), 0xa1);
        assert_eq!(test_read(c, c_layout.size() - 1), 0xc3);
        test_dealloc(allocator, a, a_layout);
        test_dealloc(allocator, c, c_layout);
    });
}

#[test]
fn alignment_prefix_and_payload_rounding_are_recovered() {
    // Showcase from the independent review: an over-aligned request must not
    // lose its alignment prefix or charge the payload size rounded to the
    // alignment. After freeing every object, the full page is reusable.
    with_allocator(|allocator, mapped| {
        allocator.with_state(|_, source| source.max_maps = 1);
        let first_layout = Layout::from_size_align(16, 16).unwrap();
        let aligned_layout = Layout::from_size_align(16, 256).unwrap();
        let last_layout = Layout::from_size_align(3584, 16).unwrap();
        let first = test_alloc(allocator, first_layout);
        let aligned = test_alloc(allocator, aligned_layout);
        let last = test_alloc(allocator, last_layout);
        assert!(!first.is_null() && !aligned.is_null() && !last.is_null());
        assert!((aligned as usize).is_multiple_of(256));
        test_write(first, 0x11, first_layout.size());
        test_write(aligned, 0x22, aligned_layout.size());
        test_write(last, 0x33, last_layout.size());
        test_dealloc(allocator, first, first_layout);
        test_dealloc(allocator, aligned, aligned_layout);
        test_dealloc(allocator, last, last_layout);
        // MEM-02: a 4 KiB extent holds a 4,080-byte single payload (16-byte
        // block header). All of it, including the recovered alignment prefix,
        // must be available again after every object is freed.
        let whole = Layout::from_size_align(4080, 16).unwrap();
        let recovered = test_alloc(allocator, whole);
        assert!(
            !recovered.is_null(),
            "all 4,080 payload bytes are reusable, including the alignment prefix"
        );
        assert_eq!(recovered, first);
        assert_eq!(mapped.load(Ordering::Relaxed), 4096);
        test_write(recovered, 0x77, whole.size());
        test_dealloc(allocator, recovered, whole);
    });
}

fn cold_map_bytes(size: usize, align: usize) -> (usize, usize) {
    let mapped = Arc::new(AtomicUsize::new(0));
    let allocator = Allocator::new(CountingSource {
        mapped: Arc::clone(&mapped),
        chunks: Vec::new(),
        max_maps: usize::MAX,
    });
    let layout = Layout::from_size_align(size, align).unwrap();
    let pointer = test_alloc(&allocator, layout);
    assert!(!pointer.is_null(), "cold allocation {size}/{align}");
    assert!(((pointer as usize) & (align - 1)) == 0);
    let bytes = mapped.load(Ordering::Relaxed);
    test_write(pointer, 0x99, size.min(256));
    test_dealloc(&allocator, pointer, layout);
    (bytes, allocator.with_state(|_, source| source.chunks.len()))
}

#[test]
fn cold_mapping_lengths_avoid_unnecessary_alignment_padding() {
    // MEM-02 revised contract: the 16-byte live tag adds one block header.
    // Cold requests with normal alignment map only the page-rounded tagged
    // block; page-sized payloads tip onto a second page because of the tag.
    // Exceptional alignments need align - 16 bytes of worst-case header
    // placement slack, all of which is recoverable prefix when unused.
    assert_eq!(cold_map_bytes(4096, 16).0, 8192);
    assert_eq!(cold_map_bytes(65535, 16).0, 69632);
    assert_eq!(cold_map_bytes(65536, 16).0, 65536);
    assert_eq!(cold_map_bytes(65536, 8192).0, 73728);
    assert_eq!(cold_map_bytes(1, 4096).0, 8192);
}

#[test]
fn unrepresentable_refill_is_rejected_before_mapping_or_draining() {
    let allocator = control_allocator(512 * 1024);
    let cached_layout = Layout::from_size_align(32_752, 16).unwrap();
    let cached = test_alloc(&allocator, cached_layout);
    assert!(!cached.is_null());
    test_dealloc(&allocator, cached, cached_layout);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert!(heap.empty_bytes() >= 32 * 1024);
        source.budget = Some(source.live_bytes);
        source.map_requests.clear();
        source.release_attempts.clear();
    });
    // 32 GiB + 4 KiB alignment slack exceeds the 16-byte-unit extent tag
    // range. The request must fail without calling map or draining the cache.
    let impossible = Layout::from_size_align(1, 1usize << 35).unwrap();
    assert!(test_alloc(&allocator, impossible).is_null());
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert!(
            source.map_requests.is_empty(),
            "unrepresentable extent must be rejected before map: {:?}",
            source.map_requests
        );
        assert!(
            source.release_attempts.is_empty(),
            "rejection must not drain cached extents"
        );
        assert!(heap.empty_bytes() >= 32 * 1024);
        source.budget = None;
    });
    let reused = test_alloc(&allocator, cached_layout);
    assert!(!reused.is_null());
    test_dealloc(&allocator, reused, cached_layout);
}

#[test]
fn huge_layouts_fail_atomically_without_overflow() {
    with_allocator(|allocator, _| {
        allocator.with_state(|_, source| source.max_maps = 0);
        let huge = Layout::from_size_align(isize::MAX as usize - 4095, 4096).unwrap();
        assert!(test_alloc(allocator, huge).is_null());
        let huge_aligned =
            Layout::from_size_align(isize::MAX as usize - ((1 << 30) - 1), 1 << 30).unwrap();
        assert!(test_alloc(allocator, huge_aligned).is_null());
        // A failed request must leave the allocator in a usable state. The
        // source still refuses maps, so an ordinary request also returns null.
        let ordinary = Layout::from_size_align(16, 16).unwrap();
        assert!(test_alloc(allocator, ordinary).is_null());
        allocator.with_state(|_, source| source.max_maps = 1);
        let live = test_alloc(allocator, ordinary);
        assert!(!live.is_null());
        test_write(live, 0xab, ordinary.size());
        test_dealloc(allocator, live, ordinary);
        let again = test_alloc(allocator, ordinary);
        assert_eq!(again, live);
        test_dealloc(allocator, again, ordinary);
    });
}

#[test]
fn failed_map_preserves_live_payload_and_salvaged_tail() {
    with_allocator(|allocator, mapped| {
        allocator.with_state(|_, source| source.max_maps = 1);
        let first_layout = Layout::from_size_align(16, 16).unwrap();
        let first = test_alloc(allocator, first_layout);
        assert!(!first.is_null());
        test_write(first, 0x6b, first_layout.size());
        // Request more than the remaining tagged tail. The map is refused;
        // the live block and exact tagged tail (16-byte header + 4,048 bytes)
        // stay owned.
        let too_big = Layout::from_size_align(5000, 16).unwrap();
        assert!(test_alloc(allocator, too_big).is_null());
        assert_eq!(test_read(first, 15), 0x6b);
        let tail_layout = Layout::from_size_align(4048, 16).unwrap();
        let tail = test_alloc(allocator, tail_layout);
        assert!(!tail.is_null());
        test_write(tail, 0x7c, tail_layout.size());
        assert_eq!(test_read(tail, 4047), 0x7c);
        assert_eq!(mapped.load(Ordering::Relaxed), 4096);
        test_dealloc(allocator, tail, tail_layout);
        test_dealloc(allocator, first, first_layout);
        let whole = Layout::from_size_align(4080, 16).unwrap();
        let recovered = test_alloc(allocator, whole);
        assert_eq!(recovered, first);
        test_dealloc(allocator, recovered, whole);
    });
}

// MEM-02 test source: carves independent page-aligned mappings from one
// contiguous arena so consecutive mappings are deliberately adjacent.
struct ArenaSource {
    _arena: Vec<u8>,
    base: usize,
    offset: usize,
    live: Vec<(usize, usize)>,
    all_ranges: Vec<(usize, usize)>,
    max_offset: usize,
}

impl ArenaSource {
    fn new(bytes: usize) -> Self {
        let mut arena = alloc_crate::vec![0u8; bytes + 4096];
        let raw = arena.as_mut_ptr() as usize;
        let base = (raw + 4095) & !4095;
        let max_offset = (raw + arena.len() - base) & !4095;
        Self {
            _arena: arena,
            base,
            offset: 0,
            live: Vec::new(),
            all_ranges: Vec::new(),
            max_offset,
        }
    }
}

// SAFETY: test source carves exclusive page-aligned ranges from one live
// arena; live ranges never overlap and are released once.
unsafe impl PageSource for ArenaSource {
    fn map(&mut self, len: usize) -> Option<*mut u8> {
        let len = (len + 4095) & !4095;
        if self.offset.checked_add(len)? > self.max_offset {
            return None;
        }
        let pointer = self.base + self.offset;
        self.offset += len;
        self.live.push((pointer, len));
        self.all_ranges.push((pointer, len));
        // Touch every page to model eager RavenBSD commitment.
        for page in (0..len).step_by(4096) {
            // SAFETY: the whole arena is live and page offsets stay inside it.
            unsafe { *((pointer + page) as *mut u8) = 0 };
        }
        Some(pointer as *mut u8)
    }

    fn unmap(&mut self, pointer: *mut u8, len: usize) {
        let address = pointer as usize;
        let Some(index) = self
            .live
            .iter()
            .position(|&(base, size)| base == address && size == len)
        else {
            std::process::abort();
        };
        self.live.swap_remove(index);
    }
}

#[test]
fn header_capacity_contract_is_explicit() {
    // MEM-02 adds a 16-byte in-band tag to every live block. A fresh 4 KiB
    // extent therefore holds at most a 4,080-byte single payload, or a 16-byte
    // payload plus a 4,048-byte payload. The old 16 + 4,080 packing is no
    // longer possible; this test establishes the revised contract.
    with_allocator(|allocator, mapped| {
        allocator.with_state(|_, source| source.max_maps = 1);
        let small = Layout::from_size_align(16, 16).unwrap();
        let old_tail = Layout::from_size_align(4080, 16).unwrap();
        let new_tail = Layout::from_size_align(4048, 16).unwrap();
        let first = test_alloc(allocator, small);
        assert!(!first.is_null());
        test_write(first, 0x12, small.size());
        assert!(
            test_alloc(allocator, old_tail).is_null(),
            "the 16-byte tag removes 16 bytes from the 4 KiB page capacity"
        );
        let tail = test_alloc(allocator, new_tail);
        assert!(!tail.is_null());
        test_write(tail, 0x34, new_tail.size());
        assert_eq!(test_read(tail, 4047), 0x34);
        assert_eq!(mapped.load(Ordering::Relaxed), 4096);
        test_dealloc(allocator, tail, new_tail);
        test_dealloc(allocator, first, small);
        let whole = Layout::from_size_align(4080, 16).unwrap();
        let recovered = test_alloc(allocator, whole);
        assert!(!recovered.is_null());
        test_write(recovered, 0x56, whole.size());
        test_dealloc(allocator, recovered, whole);
    });
}

#[test]
fn mixed_realloc_grows_and_shrinks_in_place() {
    let allocator = allocator();
    // Grow into the immediately following freed block.
    let grow_old = Layout::from_size_align(128, 16).unwrap();
    let grow_new = Layout::from_size_align(200, 16).unwrap();
    let neighbour = Layout::from_size_align(128, 16).unwrap();
    let grown = test_alloc(&allocator, grow_old);
    let guard = test_alloc(&allocator, neighbour);
    assert!(!grown.is_null() && !guard.is_null());
    test_write(grown, 0xa5, grow_old.size());
    test_dealloc(&allocator, guard, neighbour);
    let same = test_realloc(&allocator, grown, grow_old, grow_new.size());
    assert_eq!(same, grown, "growth into a free neighbour stays in place");
    for index in 0..grow_old.size() {
        assert_eq!(test_read(same, index), 0xa5);
    }
    test_write(same, 0x5a, grow_new.size());
    // Shrink with the same pointer and preserve the payload prefix.
    let same = test_realloc(&allocator, same, grow_new, 40);
    assert_eq!(same, grown, "shrink stays in place");
    for index in 0..40 {
        assert_eq!(test_read(same, index), 0x5a);
    }
    let shrunk = Layout::from_size_align(40, 16).unwrap();
    test_dealloc(&allocator, same, shrunk);
    // A shrink split creates a reusable block rather than leaking the tail.
    let probe = Layout::from_size_align(128, 16).unwrap();
    let p = test_alloc(&allocator, probe);
    assert!(!p.is_null());
    test_write(p, 0x77, probe.size());
    test_dealloc(&allocator, p, probe);
}

#[test]
fn dedicated_realloc_keeps_same_page_count_in_place() {
    let allocator = allocator();
    let old = Layout::from_size_align(66000, 16).unwrap();
    let new_size = 68000;
    let pointer = test_alloc(&allocator, old);
    assert!(!pointer.is_null());
    test_write(pointer, 0x91, old.size());
    let same = test_realloc(&allocator, pointer, old, new_size);
    assert_eq!(
        same, pointer,
        "dedicated growth within page count is in place"
    );
    for index in [0, 1, 32768, old.size() - 1] {
        assert_eq!(test_read(same, index), 0x91);
    }
    let new = Layout::from_size_align(new_size, 16).unwrap();
    test_dealloc(&allocator, same, new);
}

#[test]
fn dedicated_threshold_realloc_transitions_preserve_payload() {
    with_allocator(|allocator, _| {
        let mixed = Layout::from_size_align(65535, 16).unwrap();
        let dedicated = Layout::from_size_align(65536, 16).unwrap();
        let pointer = test_alloc(allocator, mixed);
        assert!(!pointer.is_null());
        for index in 0..mixed.size() {
            // SAFETY: pointer is live for at least `mixed.size()` bytes.
            unsafe { pointer.add(index).write(((index * 7) & 0xff) as u8) };
        }
        let grown = test_realloc(allocator, pointer, mixed, dedicated.size());
        assert!(!grown.is_null());
        assert_ne!(grown, pointer, "crossing into dedicated mappings moves");
        for index in 0..mixed.size() {
            assert_eq!(test_read(grown, index), ((index * 7) & 0xff) as u8);
        }
        // Shrinking back across the threshold must return through the mixed
        // path on dealloc and must not unmap the block as a direct mapping.
        let shrunk = test_realloc(allocator, grown, dedicated, mixed.size());
        assert!(!shrunk.is_null());
        for index in 0..mixed.size() {
            assert_eq!(test_read(shrunk, index), ((index * 7) & 0xff) as u8);
        }
        test_dealloc(allocator, shrunk, mixed);
        // The freed dedicated mapping became the one allowed spare.
        let spare = test_alloc(allocator, dedicated);
        assert!(!spare.is_null());
        test_dealloc(allocator, spare, dedicated);
    });
}

#[test]
fn realloc_failure_is_atomic_and_preserves_live_data() {
    with_allocator(|allocator, mapped| {
        allocator.with_state(|_, source| source.max_maps = 1);
        let first_layout = Layout::from_size_align(128, 16).unwrap();
        let guard_layout = Layout::from_size_align(1024, 16).unwrap();
        let first = test_alloc(allocator, first_layout);
        let guard = test_alloc(allocator, guard_layout);
        assert!(!first.is_null() && !guard.is_null());
        test_write(first, 0x3c, first_layout.size());
        test_write(guard, 0x4d, guard_layout.size());
        let failed = test_realloc(allocator, first, first_layout, 4096);
        assert!(failed.is_null(), "the fallback mapping was refused");
        for index in 0..first_layout.size() {
            assert_eq!(test_read(first, index), 0x3c);
        }
        assert_eq!(test_read(guard, guard_layout.size() - 1), 0x4d);
        assert_eq!(mapped.load(Ordering::Relaxed), 4096);
        test_dealloc(allocator, first, first_layout);
        test_dealloc(allocator, guard, guard_layout);
    });
}

#[test]
fn adjacent_independent_mappings_are_not_coalesced() {
    let source = ArenaSource::new(128 * 1024);
    let allocator = Allocator::new(source);
    let fill = Layout::from_size_align(4000, 16).unwrap();
    let a = test_alloc(&allocator, fill);
    let b = test_alloc(&allocator, fill);
    assert!(!a.is_null() && !b.is_null());
    assert_ne!(a, b);
    test_write(a, 0x11, fill.size());
    test_write(b, 0x22, fill.size());
    let initial_ranges = allocator.with_state(|_, source| source.all_ranges.clone());
    assert!(initial_ranges.len() >= 2);
    test_dealloc(&allocator, a, fill);
    test_dealloc(&allocator, b, fill);
    let large_layout = Layout::from_size_align(6000, 16).unwrap();
    let large = test_alloc(&allocator, large_layout);
    assert!(!large.is_null());
    let start = large as usize;
    let end = start + large_layout.size();
    let all = allocator.with_state(|_, source| source.all_ranges.clone());
    assert!(
        all.iter()
            .any(|&(base, len)| start >= base && end <= base + len),
        "allocation {start:#x}..{end:#x} crossed independently owned mapping boundaries"
    );
    test_write(large, 0x33, large_layout.size());
    test_dealloc(&allocator, large, large_layout);
    let _ = allocator.with_state(|_, source| source.live.len());
}

#[test]
fn bitmap_fast_path_miss_is_rescued_under_pressure() {
    let allocator = control_allocator(64 * 1024);
    // Every block fills the single 4 KiB extent exactly: four 432-byte guards
    // and three 432-byte small blocks occupy 7*28 units, the 480-byte rescue
    // block occupies 31 units, and the trailing 448-byte guard occupies 29.
    // Total = 256 units = 4096 bytes, leaving no tail in a larger bin.
    let guard_layout = Layout::from_size_align(432, 16).unwrap();
    let tail_guard_layout = Layout::from_size_align(448, 16).unwrap();
    let small_layout = Layout::from_size_align(432, 16).unwrap();
    let large_layout = Layout::from_size_align(480, 16).unwrap();
    let wanted = Layout::from_size_align(464, 16).unwrap();
    let g0 = test_alloc(&allocator, guard_layout);
    let s1 = test_alloc(&allocator, small_layout);
    let g1 = test_alloc(&allocator, guard_layout);
    let s2 = test_alloc(&allocator, small_layout);
    let g2 = test_alloc(&allocator, guard_layout);
    let s3 = test_alloc(&allocator, small_layout);
    let g3 = test_alloc(&allocator, guard_layout);
    let big = test_alloc(&allocator, large_layout);
    let g4 = test_alloc(&allocator, tail_guard_layout);
    assert!(!g0.is_null() && !s1.is_null() && !s2.is_null() && !s3.is_null());
    assert!(!big.is_null() && !g1.is_null() && !g2.is_null() && !g3.is_null());
    assert!(!g4.is_null());
    allocator.with_state(|_, source| {
        assert_eq!(source.map_lengths, alloc_crate::vec![4096]);
    });
    // Free the large block first, then three smaller blocks in the same bin:
    // the LIFO chain is s3 -> s2 -> s1 -> big. The bounded fast path probes
    // only s3/s2/s1 and sees no larger bin, so the failed refill must enter the
    // exhaustive rescue search to find `big`.
    test_dealloc(&allocator, big, large_layout);
    test_dealloc(&allocator, s1, small_layout);
    test_dealloc(&allocator, s2, small_layout);
    test_dealloc(&allocator, s3, small_layout);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        source.budget = Some(source.live_bytes);
        source.map_requests.clear();
        source.release_attempts.clear();
    });
    let pointer = test_alloc(&allocator, wanted);
    assert!(
        !pointer.is_null(),
        "rescue search must find the deeper fitting block when mapping fails"
    );
    assert_eq!(
        pointer, big,
        "rescue must return the deeper block rather than mapping or reusing a guard"
    );
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert!(
            !source.map_requests.is_empty(),
            "the failing refill path must have been attempted before rescue"
        );
        assert!(
            source.release_attempts.is_empty(),
            "rescue must find the block without draining caches"
        );
    });
    test_write(pointer, 0x6e, wanted.size());
    test_dealloc(&allocator, pointer, wanted);
    for (pointer, layout) in [
        (g0, guard_layout),
        (g1, guard_layout),
        (g2, guard_layout),
        (g3, guard_layout),
        (g4, tail_guard_layout),
    ] {
        test_dealloc(&allocator, pointer, layout);
    }
}

#[test]
fn churn_never_hands_out_overlapping_live_blocks() {
    let allocator = allocator();
    let layouts = [
        Layout::from_size_align(16, 16).unwrap(),
        Layout::from_size_align(40, 32).unwrap(),
        Layout::from_size_align(96, 64).unwrap(),
        Layout::from_size_align(200, 16).unwrap(),
        Layout::from_size_align(333, 256).unwrap(),
        Layout::from_size_align(700, 16).unwrap(),
    ];
    fn pattern(step: usize, index: usize) -> u8 {
        ((step as u8).wrapping_mul(17)).wrapping_add(index as u8)
    }
    let mut live: Vec<(*mut u8, Layout, usize)> = Vec::new();
    let mut state = 0x1234_5678_u64;
    for step in 0..2000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let choice = (state as usize) % 7;
        if choice < 4 || live.is_empty() {
            let layout = layouts[(state as usize) % layouts.len()];
            let pointer = test_alloc(&allocator, layout);
            assert!(!pointer.is_null());
            assert!(((pointer as usize) & (layout.align() - 1)) == 0);
            let start = pointer as usize;
            let end = start + layout.size();
            for &(other, other_layout, _) in &live {
                let other_start = other as usize;
                let other_end = other_start + other_layout.size();
                assert!(
                    end <= other_start || other_end <= start,
                    "step {step}: new {start:#x}..{end:#x} overlaps {other_start:#x}..{other_end:#x}"
                );
            }
            for index in 0..layout.size() {
                // SAFETY: pointer is live for `layout.size()` bytes.
                unsafe { pointer.add(index).write(pattern(step, index)) };
            }
            live.push((pointer, layout, step));
        } else {
            let index = (state as usize) % live.len();
            let (pointer, layout, alloc_step) = live.swap_remove(index);
            for byte in 0..layout.size() {
                assert_eq!(
                    test_read(pointer, byte),
                    pattern(alloc_step, byte),
                    "step {step}: payload mismatch at {byte}"
                );
            }
            test_dealloc(&allocator, pointer, layout);
        }
    }
    for (pointer, layout, alloc_step) in live {
        for byte in 0..layout.size() {
            assert_eq!(test_read(pointer, byte), pattern(alloc_step, byte));
        }
        test_dealloc(&allocator, pointer, layout);
    }
}

#[test]
fn concurrent_allocations_are_serialized_and_do_not_overlap() {
    use std::sync::Mutex;

    let allocator = allocator();
    let live_ranges: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for worker in 0..4_usize {
            let allocator = &allocator;
            let live_ranges = &live_ranges;
            scope.spawn(move || {
                let layouts = [
                    Layout::from_size_align(16 + worker * 8, 16).unwrap(),
                    Layout::from_size_align(64 + worker * 16, 32).unwrap(),
                    Layout::from_size_align(256 + worker * 32, 64).unwrap(),
                ];
                let mut slots: [Option<(*mut u8, Layout, u8)>; 16] = [None; 16];
                let mut state = 0x9e37_79b9_u64 ^ (worker as u64);
                for _ in 0..4000 {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    let slot = (state as usize) % slots.len();
                    if let Some((pointer, layout, marker)) = slots[slot].take() {
                        for index in 0..layout.size() {
                            assert_eq!(
                                test_read(pointer, index),
                                marker,
                                "worker {worker}: payload mismatch at {index}"
                            );
                        }
                        {
                            let mut ranges = live_ranges.lock().unwrap();
                            let start = pointer as usize;
                            let position = ranges
                                .iter()
                                .position(|&(range_start, _)| range_start == start)
                                .expect("live range must be registered");
                            ranges.swap_remove(position);
                        }
                        test_dealloc(allocator, pointer, layout);
                    } else {
                        let layout = layouts[(state as usize >> 8) % layouts.len()];
                        let pointer = test_alloc(allocator, layout);
                        assert!(!pointer.is_null());
                        assert!(((pointer as usize) & (layout.align() - 1)) == 0);
                        let start = pointer as usize;
                        let end = start + layout.size();
                        {
                            let mut ranges = live_ranges.lock().unwrap();
                            for &(other_start, other_end) in ranges.iter() {
                                assert!(
                                    end <= other_start || other_end <= start,
                                    "worker {worker}: new {start:#x}..{end:#x} overlaps {other_start:#x}..{other_end:#x}"
                                );
                            }
                            ranges.push((start, end));
                        }
                        let marker = ((worker as u8) << 4) ^ (state as u8);
                        test_write(pointer, marker, layout.size());
                        slots[slot] = Some((pointer, layout, marker));
                    }
                }
                for (pointer, layout, marker) in slots.into_iter().flatten() {
                    for index in 0..layout.size() {
                        assert_eq!(test_read(pointer, index), marker);
                    }
                    {
                        let mut ranges = live_ranges.lock().unwrap();
                        let start = pointer as usize;
                        let position = ranges
                            .iter()
                            .position(|&(range_start, _)| range_start == start)
                            .expect("live range must be registered");
                        ranges.swap_remove(position);
                    }
                    test_dealloc(allocator, pointer, layout);
                }
            });
        }
    });
    assert!(live_ranges.into_inner().unwrap().is_empty());
}

#[test]
fn concurrent_cross_thread_ownership_transfer_preserves_payloads() {
    use std::sync::{Barrier, Mutex};

    #[derive(Clone, Copy)]
    struct Transferred {
        pointer: *mut u8,
        layout: Layout,
        marker: u8,
    }
    // SAFETY: a Transferred value carries exclusive ownership of a live
    // allocation; the mutex/barrier hands it to exactly one receiving thread,
    // which alone reads and frees it.
    unsafe impl Send for Transferred {}

    const WORKERS: usize = 4;
    const ROUNDS: usize = 32;
    const BATCH: usize = 8;
    let allocator = allocator();
    let inboxes: Vec<Mutex<Vec<Vec<Transferred>>>> =
        (0..WORKERS).map(|_| Mutex::new(Vec::new())).collect();
    let barrier = Barrier::new(WORKERS);
    std::thread::scope(|scope| {
        for worker in 0..WORKERS {
            let allocator = &allocator;
            let inboxes = &inboxes;
            let barrier = &barrier;
            scope.spawn(move || {
                let mut state = 0x5241_5651_u64 ^ (worker as u64);
                for _ in 0..ROUNDS {
                    let incoming = inboxes[worker].lock().unwrap().pop();
                    if let Some(batch) = incoming {
                        for item in batch {
                            for index in 0..item.layout.size() {
                                assert_eq!(
                                    test_read(item.pointer, index),
                                    item.marker.wrapping_add(index as u8),
                                    "worker {worker}: transferred payload mismatch"
                                );
                            }
                            test_dealloc(allocator, item.pointer, item.layout);
                        }
                    }
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    let mut batch = Vec::with_capacity(BATCH);
                    for index in 0..BATCH {
                        let size = 24 + ((state as usize >> index) & 0xff);
                        let align = [16, 32, 64][index % 3];
                        let layout = Layout::from_size_align(size, align).unwrap();
                        let pointer = test_alloc(allocator, layout);
                        assert!(!pointer.is_null());
                        assert!(((pointer as usize) & (align - 1)) == 0);
                        let marker = (worker as u8).wrapping_mul(37).wrapping_add(index as u8);
                        for byte in 0..layout.size() {
                            // SAFETY: pointer is live for `layout.size()` bytes.
                            unsafe { pointer.add(byte).write(marker.wrapping_add(byte as u8)) };
                        }
                        batch.push(Transferred {
                            pointer,
                            layout,
                            marker,
                        });
                    }
                    inboxes[(worker + 1) % WORKERS].lock().unwrap().push(batch);
                    barrier.wait();
                }
                if let Some(batch) = inboxes[worker].lock().unwrap().pop() {
                    for item in batch {
                        for index in 0..item.layout.size() {
                            assert_eq!(
                                test_read(item.pointer, index),
                                item.marker.wrapping_add(index as u8),
                                "worker {worker}: final batch payload mismatch"
                            );
                        }
                        test_dealloc(allocator, item.pointer, item.layout);
                    }
                }
                barrier.wait();
            });
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReleaseMode {
    Success,
    Failed,
    Uncertain,
}

struct ControlSource {
    _arena: Vec<u8>,
    base: usize,
    offset: usize,
    max_offset: usize,
    live: Vec<(usize, usize)>,
    map_requests: Vec<usize>,
    map_lengths: Vec<usize>,
    release_attempts: Vec<(usize, usize)>,
    live_bytes: usize,
    budget: Option<usize>,
    max_map_len: Option<usize>,
    release_mode: ReleaseMode,
    next_release: Option<(ReleaseMode, bool)>,
    reusable: Vec<(usize, usize)>,
}

impl ControlSource {
    fn new(bytes: usize) -> Self {
        let mut arena = alloc_crate::vec![0u8; bytes + 4096];
        let raw = arena.as_mut_ptr() as usize;
        let base = (raw + 4095) & !4095;
        let max_offset = (raw + arena.len() - base) & !4095;
        Self {
            _arena: arena,
            base,
            offset: 0,
            max_offset,
            live: Vec::new(),
            map_requests: Vec::new(),
            map_lengths: Vec::new(),
            release_attempts: Vec::new(),
            live_bytes: 0,
            budget: None,
            max_map_len: None,
            release_mode: ReleaseMode::Success,
            next_release: None,
            reusable: Vec::new(),
        }
    }

    fn unique_base(&self, len: usize) -> Option<usize> {
        let pointer = self.base + self.offset;
        if self.offset.checked_add(len)? > self.max_offset {
            None
        } else {
            Some(pointer)
        }
    }

    fn remove_live(&mut self, address: usize, len: usize) {
        let Some(index) = self
            .live
            .iter()
            .position(|&(base, size)| base == address && size == len)
        else {
            std::process::abort();
        };
        self.live.swap_remove(index);
        self.live_bytes -= len;
    }
}

// SAFETY: test source grants exclusive live page-aligned arena ranges and
// reports release completion according to its configured outcome.
unsafe impl PageSource for ControlSource {
    fn map(&mut self, len: usize) -> Option<*mut u8> {
        self.map_requests.push(len);
        if let Some(limit) = self.max_map_len
            && len > limit
        {
            return None;
        }
        if let Some(budget) = self.budget
            && self.live_bytes.checked_add(len)? > budget
        {
            return None;
        }
        let (pointer, from_reusable) =
            if let Some(index) = self.reusable.iter().position(|&(_, size)| size == len) {
                let (pointer, _) = self.reusable.swap_remove(index);
                (pointer, true)
            } else {
                let pointer = self.unique_base(len)?;
                self.offset += len;
                (pointer, false)
            };
        let _ = from_reusable;
        self.live.push((pointer, len));
        self.live_bytes += len;
        self.map_lengths.push(len);
        for page in (0..len).step_by(4096) {
            // SAFETY: arena storage is live and the page offset is in range.
            unsafe { *((pointer + page) as *mut u8) = 0 };
        }
        Some(pointer as *mut u8)
    }

    fn unmap(&mut self, pointer: *mut u8, len: usize) {
        let address = pointer as usize;
        self.release_attempts.push((address, len));
        self.remove_live(address, len);
    }

    fn release(&mut self, pointer: *mut u8, len: usize) -> crate::alloc::UnmapOutcome {
        let address = pointer as usize;
        self.release_attempts.push((address, len));
        let (mode, reuse) = self
            .next_release
            .take()
            .unwrap_or((self.release_mode, true));
        match mode {
            ReleaseMode::Success => {
                self.remove_live(address, len);
                crate::alloc::UnmapOutcome::Released
            }
            ReleaseMode::Failed => crate::alloc::UnmapOutcome::Failed,
            ReleaseMode::Uncertain => {
                self.remove_live(address, len);
                if reuse {
                    self.reusable.push((address, len));
                }
                crate::alloc::UnmapOutcome::Uncertain
            }
        }
    }
}

fn control_allocator(bytes: usize) -> Allocator<ControlSource> {
    Allocator::new(ControlSource::new(bytes))
}

#[test]
fn physical_extent_conservation_reconciles_boundary_tags_and_membership() {
    let allocator = control_allocator(2 * 1024 * 1024);
    let layouts = [
        Layout::from_size_align(17, 16).unwrap(),
        Layout::from_size_align(129, 32).unwrap(),
        Layout::from_size_align(333, 64).unwrap(),
        Layout::from_size_align(700, 128).unwrap(),
        Layout::from_size_align(3000, 16).unwrap(),
    ];
    let mut live: Vec<(*mut u8, Layout, usize)> = Vec::new();
    let mut state = 0x1234_abcd_u64;
    for step in 0..400usize {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        if !(state as usize).is_multiple_of(3) || live.is_empty() {
            let request = layouts[(state as usize) % layouts.len()];
            let pointer = test_alloc(&allocator, request);
            assert!(!pointer.is_null());
            for index in 0..request.size() {
                // SAFETY: pointer is live for `request.size()` bytes.
                unsafe { pointer.add(index).write(((step + index) & 0xff) as u8) };
            }
            live.push((pointer, request, step));
        } else {
            let index = (state as usize) % live.len();
            let (pointer, request, alloc_step) = live.swap_remove(index);
            for byte in 0..request.size() {
                assert_eq!(test_read(pointer, byte), ((alloc_step + byte) & 0xff) as u8);
            }
            test_dealloc(&allocator, pointer, request);
        }
        if step % 25 == 0 {
            allocator.with_state(|heap, source| {
                let mappings = source.live.clone();
                heap.check_physical(&mappings);
            });
        }
    }
    for (pointer, request, alloc_step) in live {
        for byte in 0..request.size() {
            assert_eq!(test_read(pointer, byte), ((alloc_step + byte) & 0xff) as u8);
        }
        test_dealloc(&allocator, pointer, request);
    }
    allocator.with_state(|heap, source| {
        let mappings = source.live.clone();
        heap.check_physical(&mappings);
    });
}

#[test]
fn trivial_daemon_maps_one_page_and_retains_it() {
    let allocator = control_allocator(64 * 1024);
    let (maps_before, live_before) =
        allocator.with_state(|_, source| (source.map_lengths.len(), source.live_bytes));
    assert_eq!(maps_before, 0);
    assert_eq!(live_before, 0);
    allocator.with_state(|heap, _| heap.check_invariants());
    let layout = Layout::from_size_align(16, 16).unwrap();
    let pointer = test_alloc(&allocator, layout);
    assert!(!pointer.is_null());
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(source.map_lengths, alloc_crate::vec![4096]);
        assert_eq!(source.live_bytes, 4096);
        assert!(heap.empty_bytes() <= 4096);
    });
    test_write(pointer, 0x42, 16);
    test_dealloc(&allocator, pointer, layout);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(
            source.release_attempts.len(),
            0,
            "trivial daemon keeps one page"
        );
        assert_eq!(source.live_bytes, 4096);
        assert_eq!(heap.empty_bytes(), 4096);
        assert_eq!(heap.empty_count(), 1);
    });
}

#[test]
fn adaptive_growth_uses_4_8_16_32_kib_and_caps_at_32_kib() {
    let allocator = control_allocator(2 * 1024 * 1024);
    let layout = Layout::from_size_align(3000, 16).unwrap();
    let mut live = Vec::new();
    for index in 0..24 {
        let pointer = test_alloc(&allocator, layout);
        assert!(!pointer.is_null(), "allocation {index}");
        test_write(pointer, (index as u8).wrapping_add(1), layout.size());
        live.push(pointer);
    }
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(&source.map_lengths[..4], &[4096, 8192, 16384, 32768]);
        assert!(source.map_lengths[4..].iter().all(|&len| len == 32768));
        assert!(heap.mapped_extents() >= 5);
    });
    for pointer in live {
        test_dealloc(&allocator, pointer, layout);
    }
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert!(heap.empty_bytes() <= 64 * 1024);
        assert!(heap.empty_bytes() >= 32 * 1024);
        assert_eq!(source.live_bytes, heap.empty_bytes());
        assert!(source.release_attempts.len() >= 3);
    });
}

#[test]
fn empty_extent_reclamation_bounds_retention_without_unmapping_live_extents() {
    let allocator = control_allocator(2 * 1024 * 1024);
    let keep_layout = Layout::from_size_align(3000, 16).unwrap();
    let mut pointers = Vec::new();
    for _ in 0..20 {
        let pointer = test_alloc(&allocator, keep_layout);
        assert!(!pointer.is_null());
        test_write(pointer, 0xa5, keep_layout.size());
        pointers.push(pointer);
    }
    let peak = allocator.with_state(|_, source| source.live_bytes);
    for (index, &pointer) in pointers.iter().enumerate() {
        if index != 0 && index != 4 {
            test_dealloc(&allocator, pointer, keep_layout);
        }
    }
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert!(heap.empty_bytes() <= 64 * 1024);
        assert!(source.live_bytes <= peak);
        assert!(!source.release_attempts.is_empty());
        // Free blocks in partially live extents remain in bins, not the
        // empty-extent cache.
        assert!(source.live_bytes - heap.empty_bytes() > 0);
    });
    for index in [0_usize, 4] {
        assert_eq!(test_read(pointers[index], 2999), 0xa5);
        test_dealloc(&allocator, pointers[index], keep_layout);
    }
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert!(heap.empty_bytes() <= 64 * 1024);
        assert_eq!(source.live_bytes, heap.empty_bytes());
    });
}

#[test]
fn dedicated_spare_is_accounted_separately_from_mixed_retention() {
    let allocator = control_allocator(512 * 1024);
    let dedicated = Layout::from_size_align(65_536, 16).unwrap();
    let mixed = Layout::from_size_align(32_752, 16).unwrap();
    let spare = test_alloc(&allocator, dedicated);
    assert!(!spare.is_null());
    test_dealloc(&allocator, spare, dedicated);
    let a = test_alloc(&allocator, mixed);
    let b = test_alloc(&allocator, mixed);
    assert!(!a.is_null() && !b.is_null());
    test_dealloc(&allocator, a, mixed);
    test_dealloc(&allocator, b, mixed);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert!(heap.spare_present());
        assert_eq!(heap.empty_bytes(), 64 * 1024);
        assert_eq!(heap.empty_count(), 2);
        assert_eq!(source.live_bytes, 64 * 1024 + 64 * 1024);
        assert_eq!(source.release_attempts.len(), 0);
    });
}

#[test]
fn pressure_drain_recovers_mixed_allocation_and_resets_growth() {
    let allocator = control_allocator(512 * 1024);
    let dedicated = Layout::from_size_align(65_536, 16).unwrap();
    let mixed = Layout::from_size_align(32_752, 16).unwrap();
    let spare = test_alloc(&allocator, dedicated);
    assert!(!spare.is_null());
    test_dealloc(&allocator, spare, dedicated);
    let a = test_alloc(&allocator, mixed);
    let b = test_alloc(&allocator, mixed);
    assert!(!a.is_null() && !b.is_null());
    test_dealloc(&allocator, a, mixed);
    test_dealloc(&allocator, b, mixed);
    let limit = allocator.with_state(|_, source| {
        assert_eq!(source.live_bytes, 128 * 1024);
        source.budget = Some(128 * 1024);
        source.live_bytes
    });
    assert_eq!(limit, 128 * 1024);
    let pressure = Layout::from_size_align(40_000, 16).unwrap();
    let pointer = test_alloc(&allocator, pressure);
    assert!(
        !pointer.is_null(),
        "pressure drain must free room for the retry"
    );
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(heap.empty_bytes(), 0);
        assert!(!heap.spare_present());
        assert_eq!(source.live_bytes, 40_960);
        assert_eq!(source.release_attempts.len(), 3);
        assert_eq!(heap.release_failures(), 0);
        assert_eq!(heap.release_uncertain(), 0);
    });
    test_write(pointer, 0x77, pressure.size());
    test_dealloc(&allocator, pointer, pressure);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert!(heap.empty_bytes() <= 64 * 1024);
        assert_eq!(source.live_bytes, heap.empty_bytes());
    });
    // A failed dedicated request drains every expendable mapping; growth then
    // restarts from the 4 KiB initial extent.
    allocator.with_state(|_, source| source.budget = Some(source.live_bytes));
    let too_large = Layout::from_size_align(70_000, 16).unwrap();
    assert!(test_alloc(&allocator, too_large).is_null());
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(heap.mapped_extents(), 0);
        assert_eq!(heap.empty_bytes(), 0);
        assert!(!heap.spare_present());
        assert_eq!(source.live_bytes, 0);
        source.budget = None;
        source.map_lengths.clear();
    });
    let small = Layout::from_size_align(16, 16).unwrap();
    let fresh = test_alloc(&allocator, small);
    assert!(!fresh.is_null());
    allocator.with_state(|_, source| {
        assert_eq!(source.map_lengths, alloc_crate::vec![4096]);
    });
    test_dealloc(&allocator, fresh, small);
}

#[test]
fn pressure_drain_recovers_dedicated_allocation() {
    let allocator = control_allocator(512 * 1024);
    let dedicated = Layout::from_size_align(65_536, 16).unwrap();
    let mixed = Layout::from_size_align(32_752, 16).unwrap();
    let spare = test_alloc(&allocator, dedicated);
    assert!(!spare.is_null());
    test_dealloc(&allocator, spare, dedicated);
    let a = test_alloc(&allocator, mixed);
    assert!(!a.is_null());
    test_dealloc(&allocator, a, mixed);
    allocator.with_state(|_, source| {
        assert_eq!(source.live_bytes, 96 * 1024);
        source.budget = Some(128 * 1024);
    });
    let large = Layout::from_size_align(128 * 1024, 16).unwrap();
    let pointer = test_alloc(&allocator, large);
    assert!(
        !pointer.is_null(),
        "dedicated allocation recovers after drain"
    );
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(heap.empty_bytes(), 0);
        assert!(!heap.spare_present());
        assert_eq!(source.live_bytes, 128 * 1024);
        assert_eq!(source.release_attempts.len(), 2);
    });
    test_write(pointer, 0x99, large.size());
    test_dealloc(&allocator, pointer, large);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(source.live_bytes, 0);
        assert_eq!(heap.release_failures(), 0);
        assert_eq!(heap.release_uncertain(), 0);
    });
}

#[test]
fn failed_unmap_abandons_mapping_and_is_counted() {
    let allocator = control_allocator(512 * 1024);
    let layout = Layout::from_size_align(32_752, 16).unwrap();
    let a = test_alloc(&allocator, layout);
    let b = test_alloc(&allocator, layout);
    let c = test_alloc(&allocator, layout);
    assert!(!a.is_null() && !b.is_null() && !c.is_null());
    allocator.with_state(|_, source| {
        source.release_mode = ReleaseMode::Failed;
    });
    test_dealloc(&allocator, a, layout);
    test_dealloc(&allocator, b, layout);
    test_dealloc(&allocator, c, layout);
    let (abandoned, retained, failures, uncertain, attempts) =
        allocator.with_state(|heap, source| {
            heap.check_invariants();
            assert_eq!(heap.empty_bytes(), 64 * 1024);
            assert_eq!(heap.empty_count(), 2);
            assert_eq!(heap.mapped_extents(), 2);
            assert_eq!(heap.release_failures(), 1);
            assert_eq!(heap.release_uncertain(), 0);
            assert_eq!(source.release_attempts.len(), 1);
            (
                source.release_attempts[0],
                source.live_bytes,
                heap.release_failures(),
                heap.release_uncertain(),
                source.release_attempts.clone(),
            )
        });
    assert_eq!(failures, 1);
    assert_eq!(uncertain, 0);
    assert_eq!(abandoned.1, 32 * 1024);
    // The failed mapping remains live in the source but is no longer owned by
    // the allocator: allocations reuse the two cached extents and then map a
    // fresh extent outside the abandoned range.
    assert_eq!(retained, 3 * 32 * 1024);
    allocator.with_state(|_, source| source.release_mode = ReleaseMode::Success);
    let d = test_alloc(&allocator, layout);
    let e = test_alloc(&allocator, layout);
    let f = test_alloc(&allocator, layout);
    assert!(!d.is_null() && !e.is_null() && !f.is_null());
    for pointer in [d, e, f] {
        let start = pointer as usize;
        assert!(
            start < abandoned.0 || start >= abandoned.0 + abandoned.1,
            "allocator handed out an abandoned mapping"
        );
        test_write(pointer, 0x5e, layout.size());
    }
    test_dealloc(&allocator, d, layout);
    test_dealloc(&allocator, e, layout);
    test_dealloc(&allocator, f, layout);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        let retries = source
            .release_attempts
            .iter()
            .filter(|&&(address, _)| address == abandoned.0)
            .count();
        assert_eq!(retries, 1, "failed unmap must not be blindly retried");
        assert!(attempts.len() == 1);
    });
}

#[test]
fn uncertain_unmap_abandons_mapping_and_survives_address_reuse() {
    let allocator = control_allocator(512 * 1024);
    let layout = Layout::from_size_align(32_752, 16).unwrap();
    let a = test_alloc(&allocator, layout);
    let b = test_alloc(&allocator, layout);
    let c = test_alloc(&allocator, layout);
    assert!(!a.is_null() && !b.is_null() && !c.is_null());
    allocator.with_state(|_, source| {
        source.next_release = Some((ReleaseMode::Uncertain, true));
    });
    test_dealloc(&allocator, a, layout);
    test_dealloc(&allocator, b, layout);
    test_dealloc(&allocator, c, layout);
    let abandoned = allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(heap.empty_bytes(), 64 * 1024);
        assert_eq!(heap.mapped_extents(), 2);
        assert_eq!(heap.release_failures(), 0);
        assert_eq!(heap.release_uncertain(), 1);
        assert_eq!(source.release_attempts.len(), 1);
        assert_eq!(source.live_bytes, 64 * 1024);
        source.release_attempts[0]
    });
    // The source removed the uncertain mapping and offers the same address
    // for the next map. The allocator must treat it as fresh ownership.
    let d = test_alloc(&allocator, layout);
    let e = test_alloc(&allocator, layout);
    let f = test_alloc(&allocator, layout);
    assert!(!d.is_null() && !e.is_null() && !f.is_null());
    assert!(
        [d, e, f].iter().any(|pointer| {
            let start = *pointer as usize;
            start >= abandoned.0 && start < abandoned.0 + abandoned.1
        }),
        "the uncertain address should be reused by a fresh mapping"
    );
    test_write(d, 0xd1, layout.size());
    test_write(e, 0xe2, layout.size());
    test_write(f, 0xf3, layout.size());
    assert_eq!(test_read(d, layout.size() - 1), 0xd1);
    assert_eq!(test_read(e, layout.size() - 1), 0xe2);
    assert_eq!(test_read(f, layout.size() - 1), 0xf3);
    test_dealloc(&allocator, d, layout);
    test_dealloc(&allocator, e, layout);
    test_dealloc(&allocator, f, layout);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(heap.release_failures(), 0);
        assert_eq!(heap.release_uncertain(), 1);
        assert!(source.live_bytes == heap.empty_bytes());
    });
}

#[test]
fn pressure_failure_preserves_pinned_live_payload() {
    let allocator = control_allocator(512 * 1024);
    let pinned_layout = Layout::from_size_align(3000, 16).unwrap();
    let cache_layout = Layout::from_size_align(32_752, 16).unwrap();
    let pinned = test_alloc(&allocator, pinned_layout);
    assert!(!pinned.is_null());
    test_write(pinned, 0x4b, pinned_layout.size());
    let cached = test_alloc(&allocator, cache_layout);
    assert!(!cached.is_null());
    test_dealloc(&allocator, cached, cache_layout);
    allocator.with_state(|_, source| source.budget = Some(source.live_bytes));
    let impossible = Layout::from_size_align(200_000, 16).unwrap();
    assert!(test_alloc(&allocator, impossible).is_null());
    assert_eq!(test_read(pinned, pinned_layout.size() - 1), 0x4b);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert_eq!(heap.empty_bytes(), 0);
        assert!(source.live_bytes > 0);
        assert_eq!(source.live_bytes, 4096);
    });
    test_dealloc(&allocator, pinned, pinned_layout);
    allocator.with_state(|heap, source| {
        heap.check_invariants();
        assert!(heap.empty_bytes() <= 64 * 1024);
        assert_eq!(source.live_bytes, heap.empty_bytes());
    });
}

#[test]
fn concurrent_realloc_fallback_preserves_payloads() {
    let allocator = allocator();
    std::thread::scope(|scope| {
        for worker in 0..4_usize {
            let allocator = &allocator;
            scope.spawn(move || {
                let layouts = [
                    Layout::from_size_align(64 + worker * 8, 16).unwrap(),
                    Layout::from_size_align(192 + worker * 16, 32).unwrap(),
                    Layout::from_size_align(640 + worker * 32, 64).unwrap(),
                ];
                for round in 0..256usize {
                    let old = layouts[round % layouts.len()];
                    let guard = layouts[(round + 1) % layouts.len()];
                    let pointer = test_alloc(allocator, old);
                    let neighbour = test_alloc(allocator, guard);
                    assert!(!pointer.is_null() && !neighbour.is_null());
                    let marker = ((worker as u8) << 4) ^ ((round as u8) & 0x0f);
                    for index in 0..old.size() {
                        // SAFETY: pointer is live for `old.size()` bytes.
                        unsafe { pointer.add(index).write(marker.wrapping_add(index as u8)) };
                    }
                    let new_size = old.size() * 3 + 53;
                    let replacement = test_realloc(allocator, pointer, old, new_size);
                    assert!(!replacement.is_null());
                    for index in 0..old.size() {
                        assert_eq!(
                            test_read(replacement, index),
                            marker.wrapping_add(index as u8),
                            "worker {worker} round {round}: realloc payload mismatch"
                        );
                    }
                    let new_layout = Layout::from_size_align(new_size, old.align()).unwrap();
                    test_dealloc(allocator, replacement, new_layout);
                    test_dealloc(allocator, neighbour, guard);
                }
            });
        }
    });
}

#[test]
fn realloc_doubling_1024_to_128k_preserves_full_prefix() {
    let allocator = control_allocator(2 * 1024 * 1024);
    let mut size = 1024usize;
    let mut request = Layout::from_size_align(size, 16).unwrap();
    let mut pointer = test_alloc(&allocator, request);
    assert!(!pointer.is_null());
    for index in 0..size {
        // SAFETY: pointer is live for `size` bytes.
        unsafe { pointer.add(index).write((index & 0xff) as u8) };
    }
    while size < 131_072 {
        let old_size = size;
        let next = size * 2;
        let replacement = test_realloc(&allocator, pointer, request, next);
        assert!(!replacement.is_null(), "realloc {size}->{next}");
        for index in 0..old_size {
            assert_eq!(
                test_read(replacement, index),
                (index & 0xff) as u8,
                "prefix mismatch at {index} after {size}->{next}"
            );
        }
        // Initialize the newly exposed tail so the next growth verifies the
        // full now-live payload rather than uninitialized slack.
        for index in old_size..next {
            // SAFETY: replacement is live for `next` bytes.
            unsafe { replacement.add(index).write((index & 0xff) as u8) };
        }
        pointer = replacement;
        size = next;
        request = Layout::from_size_align(size, 16).unwrap();
    }
    test_dealloc(&allocator, pointer, request);
    allocator.with_state(|heap, _| heap.check_invariants());
}

#[test]
fn burst_workload_keeps_retention_bounded_and_reuses_extents() {
    let allocator = control_allocator(2 * 1024 * 1024);
    let layouts = [
        Layout::from_size_align(64, 16).unwrap(),
        Layout::from_size_align(512, 16).unwrap(),
        Layout::from_size_align(1500, 32).unwrap(),
        Layout::from_size_align(2048, 16).unwrap(),
    ];
    for burst in 0..8 {
        let mut pointers = Vec::new();
        for index in 0..128 {
            let layout = layouts[(index + burst) % layouts.len()];
            let pointer = test_alloc(&allocator, layout);
            assert!(!pointer.is_null());
            test_write(pointer, (burst as u8) ^ (index as u8), layout.size());
            pointers.push((pointer, layout));
        }
        for (pointer, layout) in pointers {
            test_dealloc(&allocator, pointer, layout);
        }
        allocator.with_state(|heap, source| {
            heap.check_invariants();
            assert!(heap.empty_bytes() <= 64 * 1024);
            assert!(source.live_bytes <= 64 * 1024);
        });
    }
    allocator.with_state(|heap, source| {
        assert!(heap.empty_bytes() <= 64 * 1024);
        assert_eq!(source.live_bytes, heap.empty_bytes());
    });
}
