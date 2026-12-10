// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `obstack` begin/grow/finish/free tests.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::{
    _obstack_begin, _obstack_newchunk, DEFAULT_SIZE, Obstack, free_impl, grow, obstack_alloc,
    obstack_finish,
};

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static FREES: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn chunk_alloc(size: i64) -> *mut c_void {
    ALLOCS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: `malloc` is the libc allocator and `size` is the requested chunk.
    unsafe { crate::compat::malloc(usize::try_from(size).unwrap_or(0)) }
}

unsafe extern "C" fn chunk_free(pointer: *mut c_void) {
    FREES.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the pointer came from `chunk_alloc` and is freed once.
    unsafe { crate::compat::free(pointer) };
}

#[test]
fn obstack_begin_finish_and_free_round_trip() {
    ALLOCS.store(0, Ordering::Relaxed);
    FREES.store(0, Ordering::Relaxed);
    let mut storage = MaybeUninit::<Obstack>::uninit();
    let obstack = storage.as_mut_ptr();
    // SAFETY: `obstack` is writable storage for one `struct obstack`.
    unsafe {
        assert_eq!(_obstack_begin(obstack, 0, 0, chunk_alloc, chunk_free), 1);
        assert_eq!((*obstack).chunk_size, DEFAULT_SIZE);
        let object = obstack_alloc(obstack, 8);
        assert!(!object.is_null());
        core::ptr::write_bytes(object.cast::<u8>(), 0xAB, 8);
        assert_eq!(obstack_finish(obstack), object);
        assert_eq!(ALLOCS.load(Ordering::Relaxed), 1);
        // The object is in the current chunk, so releasing at it keeps the chunk.
        free_impl(obstack, object);
        assert_eq!(FREES.load(Ordering::Relaxed), 0);
        free_impl(obstack, core::ptr::null_mut());
    }
    assert_eq!(FREES.load(Ordering::Relaxed), 1);
}

#[test]
fn obstack_newchunk_preserves_the_partial_object() {
    let mut storage = MaybeUninit::<Obstack>::uninit();
    let obstack = storage.as_mut_ptr();
    // SAFETY: `obstack` is writable storage for one `struct obstack`.
    unsafe {
        assert_eq!(_obstack_begin(obstack, 64, 0, chunk_alloc, chunk_free), 1);
        let base = (*obstack).object_base;
        core::ptr::write_bytes(base, 0xCD, 8);
        (*obstack).next_free = base.add(8);
        _obstack_newchunk(obstack, 4096);
        let moved = (*obstack).object_base;
        assert_ne!(moved, base);
        let mut copied = [0u8; 8];
        core::ptr::copy_nonoverlapping(moved, copied.as_mut_ptr(), 8);
        assert_eq!(copied, [0xCD; 8]);
        assert_eq!((*obstack).next_free, moved.add(8));
        let object = obstack_finish(obstack);
        assert_eq!(object, moved.cast::<c_void>());
        free_impl(obstack, core::ptr::null_mut());
    }
}

#[test]
fn obstack_free_returns_to_an_empty_object() {
    let mut storage = MaybeUninit::<Obstack>::uninit();
    let obstack = storage.as_mut_ptr();
    // SAFETY: `obstack` is writable storage for one `struct obstack`.
    unsafe {
        assert_eq!(_obstack_begin(obstack, 128, 0, chunk_alloc, chunk_free), 1);
        let object = obstack_alloc(obstack, 16);
        assert!(!object.is_null());
        let finished = obstack_finish(obstack);
        assert_eq!(finished, object);
        free_impl(obstack, finished);
        assert_eq!((*obstack).object_base, finished.cast::<u8>());
        assert_eq!((*obstack).next_free, finished.cast::<u8>());
        let again = obstack_alloc(obstack, 16);
        assert_eq!(again, finished);
        free_impl(obstack, core::ptr::null_mut());
    }
}

#[test]
fn obstack_grow_appends_without_finishing_the_object() {
    let mut storage = MaybeUninit::<Obstack>::uninit();
    let obstack = storage.as_mut_ptr();
    // SAFETY: `obstack` is writable storage for one `struct obstack`.
    unsafe {
        assert_eq!(_obstack_begin(obstack, 64, 0, chunk_alloc, chunk_free), 1);
        let base = (*obstack).object_base;
        grow(obstack, b"abc".as_ptr(), 3);
        grow(obstack, b"def".as_ptr(), 3);
        assert_eq!((*obstack).next_free, base.add(6));
        let finished = obstack_finish(obstack);
        assert_eq!(finished, base.cast::<c_void>());
        let mut copied = [0u8; 6];
        core::ptr::copy_nonoverlapping(finished.cast::<u8>(), copied.as_mut_ptr(), 6);
        assert_eq!(&copied, b"abcdef");
        free_impl(obstack, core::ptr::null_mut());
    }
}
