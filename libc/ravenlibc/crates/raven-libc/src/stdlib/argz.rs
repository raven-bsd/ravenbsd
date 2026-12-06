// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The `argz_*` NUL-separated argument-vector API declared by `<argz.h>`.
//!
//! The algorithms are original Rust from the published `argz.h` contract. libtool's
//! `LT_FUNC_ARGZ` sees every function, so it keeps its own `lt__argz` disabled and uses this
//! implementation. The vector is one heap block of `name\0name\0...`; all mutating calls
//! reallocate it with the libc allocator and return `error_t` (`0` or `ENOMEM`/`EINVAL`).
//!
//! The exports are split across three members so `mkmap` K4 sees at most four global text
//! symbols per archive member.
#![allow(clippy::arithmetic_side_effects)] // the pointer offsets are bounded by the vector length.

use core::ffi::{c_char, c_int};
use core::ptr;

#[cfg(target_os = "none")]
unsafe fn mem_alloc(size: usize) -> *mut u8 {
    // SAFETY: the shell allocator returns `size` writable bytes or null.
    unsafe { crate::malloc::abi_alloc(size) }
}

#[cfg(target_os = "none")]
unsafe fn mem_realloc(pointer: *mut u8, size: usize) -> *mut u8 {
    // SAFETY: `pointer` is a live block from this allocator.
    unsafe { crate::malloc::realloc::realloc(pointer.cast(), size).cast() }
}

#[cfg(target_os = "none")]
unsafe fn mem_free(pointer: *mut u8) {
    // SAFETY: `pointer` came from this allocator and is not freed twice.
    unsafe { crate::malloc::free::free(pointer.cast()) }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::undocumented_unsafe_blocks
)]
mod host_alloc {
    const HEADER: usize = 16;

    fn layout(size: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(size.saturating_add(HEADER), 16).unwrap()
    }

    pub unsafe fn alloc(size: usize) -> *mut u8 {
        let raw = unsafe { std::alloc::alloc(layout(size)) };
        if raw.is_null() {
            return raw;
        }
        unsafe { (raw as *mut usize).write(size) };
        unsafe { raw.add(HEADER) }
    }

    pub unsafe fn realloc(pointer: *mut u8, size: usize) -> *mut u8 {
        let raw = unsafe { pointer.sub(HEADER) };
        let old = unsafe { (raw as *const usize).read() };
        let fresh = unsafe { alloc(size) };
        if fresh.is_null() {
            return fresh;
        }
        unsafe {
            core::ptr::copy_nonoverlapping(pointer, fresh, old.min(size));
            free(pointer);
        }
        fresh
    }

    pub unsafe fn free(pointer: *mut u8) {
        let raw = unsafe { pointer.sub(HEADER) };
        let old = unsafe { (raw as *const usize).read() };
        unsafe { std::alloc::dealloc(raw, layout(old)) };
    }
}

#[cfg(test)]
use host_alloc::{alloc as mem_alloc, free as mem_free, realloc as mem_realloc};

#[cfg(test)]
static FAIL_ALLOC: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn alloc(size: usize) -> *mut u8 {
    #[cfg(test)]
    if FAIL_ALLOC.load(core::sync::atomic::Ordering::Relaxed) {
        return ptr::null_mut();
    }
    // SAFETY: the allocator contract.
    unsafe { mem_alloc(size) }
}

fn realloc(pointer: *mut u8, size: usize) -> *mut u8 {
    #[cfg(test)]
    if FAIL_ALLOC.load(core::sync::atomic::Ordering::Relaxed) {
        return ptr::null_mut();
    }
    // SAFETY: `pointer` is a live block from this allocator.
    unsafe { mem_realloc(pointer, size) }
}

fn free(pointer: *mut u8) {
    if pointer.is_null() {
        return;
    }
    // SAFETY: `pointer` came from this allocator.
    unsafe { mem_free(pointer) };
}

fn error(value: c_int) -> c_int {
    value
}

unsafe fn string<'a>(pointer: *const c_char) -> &'a [u8] {
    // SAFETY: the C string contract.
    unsafe { crate::ffi::cstr::slice(pointer) }
}

/// Find `needle` in `haystack` at or after `from`, returning `(start, end)`.
fn find_from(haystack: &[u8], needle: &[u8], from: usize) -> Option<(usize, usize)> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let last = haystack.len() - needle.len();
    let mut index = from;
    while index <= last {
        if haystack.get(index..index + needle.len()) == Some(needle) {
            return Some((index, index + needle.len()));
        }
        index += 1;
    }
    None
}

#[path = "argz_create.rs"]
mod argz1;
#[path = "argz_stringify.rs"]
mod argz2;
#[path = "argz_delete.rs"]
mod argz3;

pub(crate) use argz1::*;
pub(crate) use argz2::*;
pub(crate) use argz3::*;

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::undocumented_unsafe_blocks
)]
#[path = "argz_ut.rs"]
mod tests;
