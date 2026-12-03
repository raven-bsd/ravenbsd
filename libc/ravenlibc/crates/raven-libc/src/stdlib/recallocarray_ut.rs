// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the `recallocarray` C export's allocator contract.
//!
//! The export itself is target-only; these tests drive the exact `Api::recallocarray` call
//! it makes with real buffers, so growth zero-fill, shrink wipe, in-place shrink and the
//! overflow errno values are observed on the host.

use core::cell::Cell;

use raven_libc_abi::errno::{EINVAL, ENOMEM};
use raven_libc_malloc::{Api, Heap, Mallinfo2, Platform};

struct RealHeap {
    malloc_at: Cell<usize>,
    calloc_at: Cell<usize>,
    freed: Cell<usize>,
}

impl RealHeap {
    fn new(malloc_at: usize, calloc_at: usize) -> Self {
        Self {
            malloc_at: Cell::new(malloc_at),
            calloc_at: Cell::new(calloc_at),
            freed: Cell::new(0),
        }
    }
}

impl Heap for RealHeap {
    fn malloc(&self, _size: usize) -> usize {
        self.malloc_at.get()
    }
    fn free(&self, p: usize) {
        self.freed.set(p);
    }
    fn realloc(&self, _p: usize, _size: usize) -> usize {
        0
    }
    fn calloc(&self, _n: usize, _m: usize) -> usize {
        self.calloc_at.get()
    }
    fn memalign(&self, _align: usize, _size: usize) -> usize {
        0
    }
    fn usable_size(&self, _p: usize) -> usize {
        0
    }
    fn trim(&self) -> bool {
        false
    }
    fn info(&self) -> Mallinfo2 {
        Mallinfo2::default()
    }
    fn free_sized(&self, p: usize, _size: usize) {
        self.free(p);
    }
    fn free_aligned_sized(&self, p: usize, _align: usize, _size: usize) {
        self.free(p);
    }
    fn prefork(&self) {}
    fn postfork_parent(&self) {}
    fn postfork_child(&self) {}
}

struct ErrnoCell<'a> {
    errno: &'a Cell<i32>,
}

impl Platform for ErrnoCell<'_> {
    fn thread_id(&self) -> usize {
        1
    }
    fn set_errno(&self, e: i32) {
        self.errno.set(e);
    }
    fn get_errno(&self) -> i32 {
        self.errno.get()
    }
    fn write_stderr(&self, _b: &[u8]) {}
    fn abort(&self) -> ! {
        panic!("abort")
    }
    fn progname(&self) -> &[u8] {
        b"k621-recallocarray"
    }
    fn process_id(&self) -> u32 {
        7
    }
}

fn api<'a>(heap: RealHeap, errno: &'a Cell<i32>) -> Api<RealHeap, ErrnoCell<'a>> {
    Api::new(heap, ErrnoCell { errno })
}

#[test]
fn growth_copies_the_old_bytes_and_zero_fills_the_new_tail() {
    let mut old = [0xAAu8; 16];
    let mut new = [0u8; 16];
    let heap = RealHeap::new(new.as_mut_ptr() as usize, new.as_mut_ptr() as usize);
    let errno = Cell::new(0);
    let api = api(heap, &errno);
    let p = old.as_mut_ptr() as usize;

    let q = api.recallocarray(p, 8, 16, 1);

    assert_eq!(q, new.as_mut_ptr() as usize);
    assert_eq!(&new[..8], &[0xAAu8; 8]);
    assert_eq!(&new[8..], &[0u8; 8]);
    assert_eq!(&old[..8], &[0u8; 8]);
    assert_eq!(api.heap().freed.get(), p);
    assert_eq!(errno.get(), 0);
}

#[test]
fn a_large_shrink_allocates_a_new_block_and_wipes_the_old_one() {
    let mut old = [0xAAu8; 32];
    let mut new = [0u8; 32];
    let heap = RealHeap::new(new.as_mut_ptr() as usize, new.as_mut_ptr() as usize);
    let errno = Cell::new(0);
    let api = api(heap, &errno);
    let p = old.as_mut_ptr() as usize;

    let q = api.recallocarray(p, 32, 2, 1);

    assert_eq!(q, new.as_mut_ptr() as usize);
    assert_eq!(&new[..2], &[0xAAu8; 2]);
    assert_eq!(&new[2..], &[0u8; 30]);
    assert!(old.iter().all(|byte| *byte == 0));
    assert_eq!(api.heap().freed.get(), p);
}

#[test]
fn a_small_shrink_wipes_the_tail_in_place() {
    let mut block = [0xAAu8; 64];
    let heap = RealHeap::new(0, 0);
    let errno = Cell::new(0);
    let api = api(heap, &errno);
    let p = block.as_mut_ptr() as usize;

    let q = api.recallocarray(p, 64, 40, 1);

    assert_eq!(q, p);
    assert_eq!(&block[..40], &[0xAAu8; 40]);
    assert_eq!(&block[40..], &[0u8; 24]);
    assert_eq!(api.heap().freed.get(), 0);
}

#[test]
fn a_null_pointer_is_a_calloc() {
    let mut new = [0u8; 16];
    let heap = RealHeap::new(0, new.as_mut_ptr() as usize);
    let errno = Cell::new(0);
    let api = api(heap, &errno);

    let q = api.recallocarray(0, 0, 4, 4);

    assert_eq!(q, new.as_mut_ptr() as usize);
    assert_eq!(api.heap().freed.get(), 0);
}

#[test]
fn a_new_size_overflow_is_enomem_and_keeps_the_old_block() {
    let mut old = [0xAAu8; 8];
    let heap = RealHeap::new(0x2000, 0x2000);
    let errno = Cell::new(0);
    let api = api(heap, &errno);
    let p = old.as_mut_ptr() as usize;

    let q = api.recallocarray(p, 8, usize::MAX / 2 + 1, 2);

    assert_eq!(q, 0);
    assert_eq!(api.heap().freed.get(), 0);
    assert_eq!(errno.get(), ENOMEM);
}

#[test]
fn an_old_size_overflow_is_einval_and_keeps_the_old_block() {
    let mut old = [0xAAu8; 8];
    let heap = RealHeap::new(0x2000, 0x2000);
    let errno = Cell::new(0);
    let api = api(heap, &errno);
    let p = old.as_mut_ptr() as usize;

    let q = api.recallocarray(p, usize::MAX / 2 + 1, 8, 2);

    assert_eq!(q, 0);
    assert_eq!(api.heap().freed.get(), 0);
    assert_eq!(errno.get(), EINVAL);
}
