// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The `obstack` begin/grow/finish/free subset used by cronie.
//!
//! The record layout is the one in `include/obstack.h`; it is private to this
//! implementation and the header's inline accessors read the same fields.
//! glibc `malloc/obstack.c` (LGPL-2.1+) was read for the algorithm, chunk
//! growth, alignment and free rules only; this is original Rust, no text is
//! copied or translated.  The allocation handler exits because the public C
//! contract does not allow a failed chunk allocation to return.

use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};

/// The chunk prefix in front of the object bytes.
#[repr(C)]
pub struct Chunk {
    limit: *mut u8,
    prev: *mut Chunk,
    contents: [u8; 1],
}

const _: () = assert!(core::mem::offset_of!(Chunk, contents) == 16);

/// The C `struct obstack`.
#[repr(C)]
pub struct Obstack {
    chunk_size: i64,
    chunk: *mut Chunk,
    object_base: *mut u8,
    next_free: *mut u8,
    chunk_limit: *mut u8,
    temp: *mut c_void,
    alignment_mask: c_int,
    chunkfun: unsafe extern "C" fn(*mut c_void, i64) -> *mut Chunk,
    freefun: unsafe extern "C" fn(*mut c_void, *mut Chunk),
    extra_arg: *mut c_void,
    bits: u32,
}

/// Default alignment: the widest scalar alignment glibc's `DEFAULT_ALIGNMENT` derives.
const DEFAULT_ALIGNMENT: usize = align_of::<u128>();
/// Default rounding: the widest scalar size glibc's `DEFAULT_ROUNDING` derives.
const DEFAULT_ROUNDING: usize = size_of::<u128>();
/// Default chunk size: one GNU malloc block after the header slack.
const DEFAULT_SIZE: i64 = 4096
    - ((((12 + DEFAULT_ROUNDING - 1) & !(DEFAULT_ROUNDING - 1)) + 4 + DEFAULT_ROUNDING - 1)
        & !(DEFAULT_ROUNDING - 1)) as i64;

/// `use_extra_arg`.
const USE_EXTRA_ARG: u32 = 1 << 0;
/// `maybe_empty_object`.
const MAYBE_EMPTY_OBJECT: u32 = 1 << 1;
/// `alloc_failed`.
const ALLOC_FAILED: u32 = 1 << 2;

type PlainChunk = unsafe extern "C" fn(i64) -> *mut c_void;
type PlainFree = unsafe extern "C" fn(*mut c_void);

unsafe extern "C" {
    fn abort() -> !;
}

/// Whether a bit is set.
fn bit(obstack: &Obstack, mask: u32) -> bool {
    obstack.bits & mask != 0
}

/// Set or clear a bit.
fn set_bit(obstack: &mut Obstack, mask: u32, value: bool) {
    if value {
        obstack.bits |= mask;
    } else {
        obstack.bits &= !mask;
    }
}

/// Allocate one chunk through the caller's hook.
unsafe fn call_chunk(obstack: &Obstack, size: i64) -> *mut Chunk {
    // SAFETY: the hook was stored by a begin call and the plain/extra flag selects its ABI.
    unsafe {
        if bit(obstack, USE_EXTRA_ARG) {
            (obstack.chunkfun)(obstack.extra_arg, size)
        } else {
            let plain: PlainChunk = core::mem::transmute(obstack.chunkfun);
            plain(size).cast::<Chunk>()
        }
    }
}

/// Free one chunk through the caller's hook.
unsafe fn call_free(obstack: &Obstack, chunk: *mut Chunk) {
    // SAFETY: the hook was stored by a begin call and the plain/extra flag selects its ABI.
    unsafe {
        if bit(obstack, USE_EXTRA_ARG) {
            (obstack.freefun)(obstack.extra_arg, chunk);
        } else {
            let plain: PlainFree = core::mem::transmute(obstack.freefun);
            plain(chunk.cast::<c_void>());
        }
    }
}

/// The aborting default allocation handler.
fn alloc_failed() -> ! {
    // SAFETY: abort never returns and takes no arguments.
    unsafe { abort() }
}

/// Align `value` up to the obstack's alignment mask.
fn align(value: *mut u8, mask: usize) -> *mut u8 {
    ((value as usize).wrapping_add(mask) & !mask) as *mut u8
}

/// The aligned object base inside a fresh chunk.
fn chunk_base(chunk: *mut Chunk, mask: usize) -> *mut u8 {
    // SAFETY: `chunk` is a live chunk and `contents` is in bounds.
    let contents = unsafe { (chunk as *mut u8).add(core::mem::offset_of!(Chunk, contents)) };
    align(contents, mask)
}

/// Initialise an obstack with a caller-supplied allocator (no extra argument).
///
/// # Safety
/// `obstack` is a live `struct obstack`; both hooks are valid for the lifetime of the obstack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _obstack_begin(
    obstack: *mut Obstack,
    size: c_int,
    alignment: c_int,
    chunkfun: PlainChunk,
    freefun: PlainFree,
) -> c_int {
    if obstack.is_null() {
        return 0;
    }
    // SAFETY: the caller supplied a live obstack.
    unsafe {
        begin(
            obstack,
            size,
            alignment,
            chunkfun,
            freefun,
            core::ptr::null_mut(),
            false,
        )
    }
}

/// Initialise an obstack and return the object base.
unsafe fn begin(
    obstack: *mut Obstack,
    size: c_int,
    alignment: c_int,
    chunkfun: PlainChunk,
    freefun: PlainFree,
    extra_arg: *mut c_void,
    use_extra_arg: bool,
) -> c_int {
    let alignment = if alignment == 0 {
        DEFAULT_ALIGNMENT
    } else {
        usize::try_from(alignment).unwrap_or(DEFAULT_ALIGNMENT)
    };
    let size = if size == 0 {
        DEFAULT_SIZE
    } else {
        i64::from(size)
    };
    // SAFETY: the caller supplied a live obstack.
    let obstack = unsafe { &mut *obstack };
    // SAFETY: the two function-pointer ABIs are the C cast in `_obstack_begin`.
    obstack.chunkfun = unsafe {
        core::mem::transmute::<PlainChunk, unsafe extern "C" fn(*mut c_void, i64) -> *mut Chunk>(
            chunkfun,
        )
    };
    obstack.freefun = unsafe {
        core::mem::transmute::<PlainFree, unsafe extern "C" fn(*mut c_void, *mut Chunk)>(freefun)
    };
    obstack.chunk_size = size;
    obstack.alignment_mask = c_int::try_from(alignment.saturating_sub(1)).unwrap_or(c_int::MAX);
    obstack.extra_arg = extra_arg;
    set_bit(obstack, USE_EXTRA_ARG, use_extra_arg);
    // SAFETY: the hook is now initialised.
    let chunk = unsafe { call_chunk(obstack, size) };
    if chunk.is_null() {
        alloc_failed();
    }
    obstack.chunk = chunk;
    let mask = usize::try_from(obstack.alignment_mask).unwrap_or(0);
    let base = chunk_base(chunk, mask);
    obstack.object_base = base;
    obstack.next_free = base;
    // SAFETY: the chunk allocation is `size` bytes (the hook contract).
    let limit = unsafe { (chunk as *mut u8).add(usize::try_from(size).unwrap_or(0)) };
    // SAFETY: `chunk` is a live allocation of `size` bytes.
    unsafe {
        (*chunk).limit = limit;
        (*chunk).prev = core::ptr::null_mut();
    }
    obstack.chunk_limit = limit;
    set_bit(obstack, MAYBE_EMPTY_OBJECT, false);
    set_bit(obstack, ALLOC_FAILED, false);
    1
}

/// Grow the current chunk so `length` more bytes fit, preserving the object.
///
/// # Safety
/// `obstack` is a live initialised obstack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _obstack_newchunk(obstack: *mut Obstack, length: c_int) {
    if obstack.is_null() {
        return;
    }
    // SAFETY: the caller supplied a live obstack.
    let obstack = unsafe { &mut *obstack };
    let old_chunk = obstack.chunk;
    let obj_size = (obstack.next_free as usize).saturating_sub(obstack.object_base as usize) as i64;
    let length = i64::from(length);
    let mask = i64::from(obstack.alignment_mask);
    let mut new_size = obj_size
        .saturating_add(length)
        .saturating_add(obj_size >> 3)
        .saturating_add(mask)
        .saturating_add(100);
    if new_size < obstack.chunk_size {
        new_size = obstack.chunk_size;
    }
    // SAFETY: the hook is initialised.
    let new_chunk = unsafe { call_chunk(obstack, new_size) };
    if new_chunk.is_null() {
        alloc_failed();
    }
    obstack.chunk = new_chunk;
    // SAFETY: `new_chunk` is a live allocation of `new_size` bytes.
    let limit = unsafe { (new_chunk as *mut u8).add(usize::try_from(new_size).unwrap_or(0)) };
    unsafe {
        (*new_chunk).prev = old_chunk;
        (*new_chunk).limit = limit;
    }
    obstack.chunk_limit = limit;
    let base = chunk_base(new_chunk, obstack.alignment_mask as usize);
    // SAFETY: the old object is `obj_size` readable bytes and the new chunk has room for them.
    unsafe {
        core::ptr::copy_nonoverlapping(
            obstack.object_base,
            base,
            usize::try_from(obj_size).unwrap_or(0),
        );
    }
    if !bit(obstack, MAYBE_EMPTY_OBJECT)
        && obstack.object_base == chunk_base(old_chunk, obstack.alignment_mask as usize)
    {
        // SAFETY: `old_chunk` is live and linked; the free hook releases it after the copy.
        unsafe {
            (*new_chunk).prev = (*old_chunk).prev;
            call_free(obstack, old_chunk);
        }
    }
    obstack.object_base = base;
    // SAFETY: the copied object is `obj_size` bytes from the base.
    obstack.next_free = unsafe { base.add(usize::try_from(obj_size).unwrap_or(0)) };
    set_bit(obstack, MAYBE_EMPTY_OBJECT, false);
}

/// Make room for `length` bytes, then advance the free pointer.
unsafe fn blank(obstack: &mut Obstack, length: usize) {
    let room = (obstack.chunk_limit as usize).saturating_sub(obstack.next_free as usize);
    if room < length {
        // SAFETY: the obstack is live.
        unsafe { _obstack_newchunk(obstack, c_int::try_from(length).unwrap_or(c_int::MAX)) };
    }
    obstack.next_free = (obstack.next_free as usize).wrapping_add(length) as *mut u8;
}

/// Append `length` bytes to the current object without finishing it.
///
/// This is the C `obstack_grow` macro's two steps (`obstack_make_room` then the
/// `memcpy` that advances `next_free`) in one Rust body.
///
/// # Safety
/// `obstack` is a live initialised obstack; `data` is readable for `length` bytes.
pub(crate) unsafe fn grow(obstack: *mut Obstack, data: *const u8, length: usize) {
    if obstack.is_null() {
        return;
    }
    // SAFETY: the caller supplied a live obstack.
    let obstack = unsafe { &mut *obstack };
    let room = (obstack.chunk_limit as usize).saturating_sub(obstack.next_free as usize);
    if room < length {
        // SAFETY: the obstack is live.
        unsafe { _obstack_newchunk(obstack, c_int::try_from(length).unwrap_or(c_int::MAX)) };
    }
    // SAFETY: there are `length` writable bytes at `next_free` and `data` is readable.
    unsafe { core::ptr::copy_nonoverlapping(data, obstack.next_free, length) };
    obstack.next_free = (obstack.next_free as usize).wrapping_add(length) as *mut u8;
}

/// Finish the current object and return its base.
unsafe fn finish(obstack: &mut Obstack) -> *mut c_void {
    let value = obstack.object_base;
    if obstack.next_free == value {
        set_bit(obstack, MAYBE_EMPTY_OBJECT, true);
    }
    let aligned = align(obstack.object_base, obstack.alignment_mask as usize);
    let limit = obstack.chunk_limit as usize;
    obstack.next_free = if aligned as usize > limit {
        obstack.chunk_limit
    } else {
        aligned
    };
    obstack.object_base = obstack.next_free;
    value.cast::<c_void>()
}

/// Allocate `length` bytes as a new object.
///
/// # Safety
/// `obstack` is a live initialised obstack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obstack_alloc(obstack: *mut Obstack, length: c_int) -> *mut c_void {
    if obstack.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the caller supplied a live obstack.
    let obstack = unsafe { &mut *obstack };
    let length = usize::try_from(length).unwrap_or(0);
    // SAFETY: the obstack is live.
    unsafe { blank(obstack, length) };
    // SAFETY: the obstack is live.
    unsafe { finish(obstack) }
}

/// Finish the current object and return its base.
///
/// # Safety
/// `obstack` is a live initialised obstack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obstack_finish(obstack: *mut Obstack) -> *mut c_void {
    if obstack.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the caller supplied a live obstack.
    unsafe { finish(&mut *obstack) }
}

/// Release every chunk and object at or above `obj`.
///
/// # Safety
/// `obstack` is a live initialised obstack; `obj` is null or points into it.
pub(crate) unsafe fn free_impl(obstack: *mut Obstack, obj: *mut c_void) {
    if obstack.is_null() {
        return;
    }
    // SAFETY: the caller supplied a live obstack.
    let obstack = unsafe { &mut *obstack };
    let target = obj as usize;
    let mut chunk = obstack.chunk;
    while !chunk.is_null() {
        let address = chunk as usize;
        // SAFETY: the chunk is live and linked.
        let limit = unsafe { (*chunk).limit as usize };
        if address < target && target <= limit {
            break;
        }
        // SAFETY: the chunk is live and linked.
        let previous = unsafe { (*chunk).prev };
        // SAFETY: the chunk is no longer referenced.
        unsafe { call_free(obstack, chunk) };
        chunk = previous;
        set_bit(obstack, MAYBE_EMPTY_OBJECT, true);
    }
    if !chunk.is_null() {
        obstack.object_base = obj as *mut u8;
        obstack.next_free = obj as *mut u8;
        // SAFETY: the chunk is live.
        obstack.chunk_limit = unsafe { (*chunk).limit };
        obstack.chunk = chunk;
    } else if !obj.is_null() {
        alloc_failed();
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
#[path = "obstack_begin_ut.rs"]
mod tests;
