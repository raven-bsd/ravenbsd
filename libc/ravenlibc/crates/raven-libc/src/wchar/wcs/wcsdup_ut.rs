// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Donor-table tests for `wcsdup`.

use super::*;

fn release(pointer: *mut u32) {
    // SAFETY: the pointer came from wcsdup's malloc call.
    unsafe { crate::malloc::free::free(pointer.cast()) };
}

#[test]
fn empty_string_allocates_one_terminator() {
    let source = [0u32];
    let copy = unsafe { wcsdup(source.as_ptr()) };
    assert!(!copy.is_null());
    assert_ne!(copy, source.as_ptr().cast_mut());
    // SAFETY: the copy is the one-unit allocation just returned.
    assert_eq!(unsafe { *copy }, 0);
    release(copy);
}

#[test]
fn one_character_is_copied_with_terminator() {
    let source = [b'a' as u32, 0];
    let copy = unsafe { wcsdup(source.as_ptr()) };
    assert!(!copy.is_null());
    // SAFETY: the donor allocation is len + 1 units.
    assert_eq!(unsafe { core::slice::from_raw_parts(copy, 2) }, &source);
    assert_eq!(unsafe { super::super::wcslen_impl(copy) }, 1);
    release(copy);
}

#[test]
fn multi_character_copy_is_equal_and_terminated() {
    let source = [
        b'h' as u32,
        b'e' as u32,
        b'l' as u32,
        b'l' as u32,
        b'o' as u32,
        0,
    ];
    let copy = unsafe { wcsdup(source.as_ptr()) };
    assert!(!copy.is_null());
    // SAFETY: six units were allocated and copied.
    assert_eq!(unsafe { core::slice::from_raw_parts(copy, 6) }, &source);
    assert_eq!(unsafe { super::super::wcslen_impl(copy) }, 5);
    // SAFETY: the terminator is the last allocated unit.
    assert_eq!(unsafe { *copy.add(5) }, 0);
    release(copy);
}

#[test]
fn copy_is_independent_of_the_source() {
    let source = [b'a' as u32, b'b' as u32, 0];
    let copy = unsafe { wcsdup(source.as_ptr()) };
    assert!(!copy.is_null());
    // SAFETY: the first unit of both arrays is writable/readable.
    unsafe { *copy = b'X' as u32 };
    assert_eq!(source[0], b'a' as u32);
    // SAFETY: three units were allocated.
    assert_eq!(
        unsafe { core::slice::from_raw_parts(copy, 3) },
        &[b'X' as u32, b'b' as u32, 0]
    );
    release(copy);
}

#[test]
fn null_input_returns_null() {
    assert!(unsafe { wcsdup(core::ptr::null()) }.is_null());
}
