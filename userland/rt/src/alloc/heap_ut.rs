// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use core::alloc::Layout;

use alloc_crate::vec::Vec;

use super::{Heap, ReallocStart, placement_prefix};
use crate::alloc::block::BlockHeader;
use crate::alloc::layout::{BLOCK_HEADER, MIN_BLOCK};

struct TestArena {
    arena: Vec<u8>,
    base: usize,
    offset: usize,
    live: Vec<(usize, usize)>,
    max_offset: usize,
}

impl TestArena {
    fn new(bytes: usize) -> Self {
        let mut arena = alloc_crate::vec![0u8; bytes + 4096];
        let raw = arena.as_mut_ptr() as usize;
        let base = (raw + 4095) & !4095;
        let max_offset = (raw + arena.len() - base) & !4095;
        Self {
            arena,
            base,
            offset: 0,
            live: Vec::new(),
            max_offset,
        }
    }
}

// SAFETY: test arena returns exclusive page-aligned live ranges and unmaps
// each one once without re-entering the allocator.
unsafe impl crate::alloc::PageSource for TestArena {
    fn map(&mut self, len: usize) -> Option<*mut u8> {
        let len = (len + 4095) & !4095;
        if self.offset.checked_add(len)? > self.max_offset {
            return None;
        }
        let pointer = self.base + self.offset;
        self.offset += len;
        self.live.push((pointer, len));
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

fn layout(size: usize, align: usize) -> Layout {
    Layout::from_size_align(size, align).unwrap()
}

#[test]
fn heap_alloc_free_preserves_bin_and_empty_invariants() {
    let mut source = TestArena::new(64 * 1024);
    let mut heap = Heap::new();
    let first = layout(40, 16);
    let second = layout(100, 32);
    let a = heap.alloc(&mut source, first);
    let b = heap.alloc(&mut source, second);
    assert!(!a.is_null() && !b.is_null());
    assert!((b as usize).is_multiple_of(32));
    // SAFETY: both pointers are live allocations of at least the tested bytes.
    unsafe {
        a.write_bytes(0x11, first.size());
        b.write_bytes(0x22, second.size());
    }
    heap.check_physical(&source.live);
    heap.dealloc(&mut source, a, first);
    heap.check_physical(&source.live);
    heap.dealloc(&mut source, b, second);
    heap.check_physical(&source.live);
    assert_eq!(heap.mapped_extents(), 1);
    assert_eq!(heap.empty_count(), 1);
    assert!(heap.empty_bytes() <= 4096);
    let again = heap.alloc(&mut source, layout(4000, 16));
    assert!(!again.is_null());
    heap.check_physical(&source.live);
    heap.dealloc(&mut source, again, layout(4000, 16));
    heap.check_physical(&source.live);
    let _ = &mut source.arena;
}

#[test]
fn physical_extent_blocks_reconcile_with_free_lists() {
    let mut source = TestArena::new(512 * 1024);
    let mut heap = Heap::new();
    let layouts = [
        layout(24, 16),
        layout(129, 32),
        layout(333, 64),
        layout(700, 16),
        layout(2048, 16),
    ];
    let mut live: Vec<(*mut u8, Layout, u8)> = Vec::new();
    for index in 0..40usize {
        let request = layouts[index % layouts.len()];
        let pointer = heap.alloc(&mut source, request);
        assert!(!pointer.is_null());
        let marker = (index as u8).wrapping_mul(29).wrapping_add(3);
        // SAFETY: pointer is live for `request.size()` bytes.
        unsafe { pointer.write_bytes(marker, request.size()) };
        live.push((pointer, request, marker));
        heap.check_physical(&source.live);
        if index % 7 == 3 {
            let (pointer, request, marker) = live.swap_remove(index % live.len());
            for byte in 0..request.size() {
                // SAFETY: pointer is live for `request.size()` bytes.
                assert_eq!(unsafe { pointer.add(byte).read() }, marker);
            }
            heap.dealloc(&mut source, pointer, request);
            heap.check_physical(&source.live);
        }
    }
    heap.check_physical(&source.live);
    for (pointer, request, marker) in live {
        for byte in 0..request.size() {
            // SAFETY: pointer is live for `request.size()` bytes.
            assert_eq!(unsafe { pointer.add(byte).read() }, marker);
        }
        heap.dealloc(&mut source, pointer, request);
    }
    heap.check_physical(&source.live);
    assert!(heap.empty_bytes() <= 64 * 1024);
    let mapped_bytes: usize = source.live.iter().map(|&(_, len)| len).sum();
    assert_eq!(mapped_bytes, heap.empty_bytes());
}

#[test]
fn realloc_start_returns_move_without_freeing_old() {
    let mut source = TestArena::new(256 * 1024);
    let mut heap = Heap::new();
    let old = layout(128, 16);
    let guard = layout(128, 16);
    let old_pointer = heap.alloc(&mut source, old);
    let guard_pointer = heap.alloc(&mut source, guard);
    assert!(!old_pointer.is_null() && !guard_pointer.is_null());
    // SAFETY: old_pointer is live for 128 bytes.
    unsafe { old_pointer.write_bytes(0x5a, 128) };
    let new = layout(512, 16);
    let outcome = heap.realloc_start(&mut source, old_pointer, old, new);
    let ReallocStart::Move(replacement) = outcome else {
        panic!("blocked neighbour must force a moving realloc");
    };
    assert_ne!(replacement, old_pointer);
    // The old block remains live and intact until the caller copies and frees it.
    // SAFETY: old_pointer is still owned by the caller.
    unsafe {
        for index in 0..128 {
            assert_eq!(old_pointer.add(index).read(), 0x5a);
            replacement.add(index).write(0x5a);
        }
    }
    heap.check_physical(&source.live);
    heap.dealloc(&mut source, old_pointer, old);
    heap.check_physical(&source.live);
    heap.dealloc(&mut source, replacement, new);
    heap.dealloc(&mut source, guard_pointer, guard);
    heap.check_physical(&source.live);
}

#[test]
fn heap_realloc_shrink_and_grow_keep_pointer() {
    let mut source = TestArena::new(64 * 1024);
    let mut heap = Heap::new();
    let first = layout(128, 16);
    let neighbour = layout(128, 16);
    let a = heap.alloc(&mut source, first);
    let b = heap.alloc(&mut source, neighbour);
    assert!(!a.is_null() && !b.is_null());
    // SAFETY: a is live for 128 bytes.
    unsafe { a.write_bytes(0xa5, 128) };
    heap.dealloc(&mut source, b, neighbour);
    let grown = match heap.realloc_start(&mut source, a, first, layout(200, 16)) {
        ReallocStart::InPlace(pointer) => pointer,
        other => panic!("expected in-place grow, got {other:?}"),
    };
    assert_eq!(grown, a);
    // SAFETY: grown is live for 200 bytes; check preserved prefix.
    unsafe {
        for index in 0..128 {
            assert_eq!(grown.add(index).read(), 0xa5);
        }
        grown.write_bytes(0x5c, 200);
    }
    let shrunk = match heap.realloc_start(&mut source, grown, layout(200, 16), layout(32, 16)) {
        ReallocStart::InPlace(pointer) => pointer,
        other => panic!("expected in-place shrink, got {other:?}"),
    };
    assert_eq!(shrunk, a);
    heap.check_physical(&source.live);
    heap.dealloc(&mut source, shrunk, layout(32, 16));
    heap.check_physical(&source.live);
}

#[repr(C, align(16))]
struct AlignedBuffer([u64; 512]);

#[test]
fn placement_prefix_accounts_for_header_and_minimum_block() {
    let mut buffer = AlignedBuffer([0; 512]);
    let block = buffer.0.as_mut_ptr().cast::<u8>();
    let header = BlockHeader::new(8, 0, 0, 8, true);
    assert_eq!(placement_prefix(block, &header, 4, 16), Some(0));
    // Requesting more than the block holds is refused.
    assert_eq!(placement_prefix(block, &header, 9, 16), None);
    assert_eq!(BLOCK_HEADER, 16);
    assert_eq!(MIN_BLOCK, 32);
}
