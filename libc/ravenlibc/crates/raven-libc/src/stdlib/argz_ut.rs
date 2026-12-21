// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use super::{argz1::*, argz2::*, argz3::*};
use raven_libc_abi::errno::{EINVAL, ENOMEM};

unsafe fn bytes<'a>(argz: *const c_char, len: usize) -> &'a [u8] {
    // SAFETY: the caller's vector has `len` bytes.
    unsafe { core::slice::from_raw_parts(argz.cast::<u8>(), len) }
}

fn c(text: &'static [u8]) -> *const c_char {
    text.as_ptr().cast::<c_char>()
}

fn create(parts: &[&'static [u8]]) -> (*mut c_char, usize) {
    let mut pointers: alloc::vec::Vec<*const c_char> = parts.iter().map(|part| c(part)).collect();
    pointers.push(ptr::null());
    let mut argz: *mut c_char = ptr::null_mut();
    let mut len = 0usize;
    // SAFETY: the NULL-terminated array and the two writable outputs.
    assert_eq!(
        unsafe { argz_create(pointers.as_ptr(), &mut argz, &mut len) },
        0
    );
    (argz, len)
}

#[test]
fn argz_create_packs_and_count_walks_every_entry() {
    let (argz, len) = create(&[b"a\0", b"bb\0"]);
    assert_eq!(len, 5);
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0bb\0");
    assert_eq!(unsafe { argz_count(argz, len) }, 2);
    let first = unsafe { argz_next(argz, len, ptr::null()) };
    assert_eq!(first, argz);
    let second = unsafe { argz_next(argz, len, first) };
    assert_eq!(second, unsafe { argz.add(2) });
    assert!(unsafe { argz_next(argz, len, second) }.is_null());
    free(argz.cast::<u8>());
}

#[test]
fn argz_create_with_no_arguments_is_empty() {
    let mut argz: *mut c_char = c(b"stale\0").cast_mut();
    let mut len = 99usize;
    let empty: [*const c_char; 1] = [ptr::null()];
    assert_eq!(
        unsafe { argz_create(empty.as_ptr(), &mut argz, &mut len) },
        0
    );
    assert!(argz.is_null());
    assert_eq!(len, 0);
}

#[test]
fn argz_create_sep_keeps_empty_fields() {
    let mut argz: *mut c_char = ptr::null_mut();
    let mut len = 0usize;
    assert_eq!(
        unsafe { argz_create_sep(c(b"a:b::c\0"), b':' as c_int, &mut argz, &mut len) },
        0
    );
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0b\0\0c\0");
    assert_eq!(unsafe { argz_count(argz, len) }, 4);
    free(argz.cast::<u8>());
}

#[test]
fn argz_add_and_append_keep_the_vector_consistent() {
    let (mut argz, mut len) = create(&[b"a\0"]);
    assert_eq!(unsafe { argz_add(&mut argz, &mut len, c(b"bb\0")) }, 0);
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0bb\0");
    assert_eq!(
        unsafe { argz_append(&mut argz, &mut len, c(b"xy\0"), 3) },
        0
    );
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0bb\0xy\0");
    // A NULL add and a zero append are no-ops.
    assert_eq!(unsafe { argz_add(&mut argz, &mut len, ptr::null()) }, 0);
    assert_eq!(
        unsafe { argz_append(&mut argz, &mut len, ptr::null(), 0) },
        0
    );
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0bb\0xy\0");
    free(argz.cast::<u8>());
}

#[test]
fn argz_add_sep_splits_each_part() {
    let (mut argz, mut len) = create(&[b"a\0"]);
    assert_eq!(
        unsafe { argz_add_sep(&mut argz, &mut len, c(b"b:c\0"), b':' as c_int) },
        0
    );
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0b\0c\0");
    free(argz.cast::<u8>());
}

#[test]
fn argz_delete_removes_one_entry_and_empties_the_last() {
    let (mut argz, mut len) = create(&[b"a\0", b"bb\0", b"ccc\0"]);
    assert_eq!(unsafe { argz_delete(&mut argz, &mut len, argz.add(2)) }, 0);
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0ccc\0");
    assert_eq!(unsafe { argz_delete(&mut argz, &mut len, argz.add(2)) }, 0);
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0");
    assert_eq!(unsafe { argz_delete(&mut argz, &mut len, argz) }, 0);
    assert!(argz.is_null());
    assert_eq!(len, 0);
}

#[test]
fn argz_insert_before_null_appends_and_middle_entry_inserts() {
    let (mut argz, mut len) = create(&[b"a\0", b"c\0"]);
    assert_eq!(
        unsafe { argz_insert(&mut argz, &mut len, ptr::null_mut(), c(b"d\0")) },
        0
    );
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0c\0d\0");
    let before = unsafe { argz.add(2) };
    assert_eq!(
        unsafe { argz_insert(&mut argz, &mut len, before, c(b"b\0")) },
        0
    );
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0b\0c\0d\0");
    free(argz.cast::<u8>());
}

#[test]
fn argz_insert_rejects_a_pointer_outside_the_vector() {
    let (mut argz, mut len) = create(&[b"a\0"]);
    let outside = unsafe { argz.add(len + 8) };
    assert_eq!(
        unsafe { argz_insert(&mut argz, &mut len, outside, c(b"b\0")) },
        error(EINVAL)
    );
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0");
    free(argz.cast::<u8>());
}

#[test]
fn argz_replace_rewrites_every_occurrence() {
    let (mut argz, mut len) = create(&[b"a\0", b"b\0", b"a\0"]);
    let mut count = 0u32;
    assert_eq!(
        unsafe { argz_replace(&mut argz, &mut len, c(b"a\0"), c(b"X\0"), &mut count) },
        0
    );
    assert_eq!(count, 2);
    assert_eq!(unsafe { bytes(argz, len) }, b"X\0b\0X\0");
    // A longer replacement grows the vector.
    assert_eq!(
        unsafe { argz_replace(&mut argz, &mut len, c(b"X\0"), c(b"long\0"), &mut count) },
        0
    );
    assert_eq!(count, 2);
    assert_eq!(unsafe { bytes(argz, len) }, b"long\0b\0long\0");
    // An absent needle leaves the vector untouched.
    assert_eq!(
        unsafe { argz_replace(&mut argz, &mut len, c(b"zz\0"), c(b"y\0"), &mut count) },
        0
    );
    assert_eq!(count, 0);
    assert_eq!(unsafe { bytes(argz, len) }, b"long\0b\0long\0");
    free(argz.cast::<u8>());
}

#[test]
fn argz_replace_rejects_an_empty_needle() {
    let (mut argz, mut len) = create(&[b"a\0"]);
    let mut count = 7u32;
    assert_eq!(
        unsafe { argz_replace(&mut argz, &mut len, c(b"\0"), c(b"b\0"), &mut count) },
        error(EINVAL)
    );
    assert_eq!(count, 7);
    free(argz.cast::<u8>());
}

#[test]
fn argz_stringify_and_extract_share_the_vector() {
    let (argz, len) = create(&[b"a\0", b"b\0", b"c\0"]);
    let mut argv = [ptr::null_mut(); 4];
    unsafe { argz_extract(argz, len, argv.as_mut_ptr()) };
    assert_eq!(argv[0], argz);
    assert_eq!(argv[1], unsafe { argz.add(2) });
    assert_eq!(argv[2], unsafe { argz.add(4) });
    assert!(argv[3].is_null());
    unsafe { argz_stringify(argz, len, b'-' as c_int) };
    assert_eq!(unsafe { bytes(argz, len) }, b"a-b-c\0");
    free(argz.cast::<u8>());
}

#[test]
fn malformed_vectors_are_bounded_by_the_length() {
    let (argz, _len) = create(&[b"a\0", b"b\0"]);
    // A length that stops after the first NUL must not walk the second entry.
    assert_eq!(unsafe { argz_count(argz, 2) }, 1);
    assert!(unsafe { argz_next(argz, 2, argz) }.is_null());
    assert_eq!(unsafe { argz_count(argz, 0) }, 0);
    free(argz.cast::<u8>());
    assert_eq!(unsafe { argz_count(ptr::null(), 8) }, 0);
    assert!(unsafe { argz_next(ptr::null(), 0, ptr::null()) }.is_null());
}

#[test]
fn allocation_failure_is_enomem() {
    FAIL_ALLOC.store(true, core::sync::atomic::Ordering::Relaxed);
    let (mut argz, mut len) = (ptr::null_mut(), 0usize);
    let argv = [c(b"a\0"), ptr::null()];
    assert_eq!(
        unsafe { argz_create(argv.as_ptr(), &mut argz, &mut len) },
        error(ENOMEM)
    );

    FAIL_ALLOC.store(false, core::sync::atomic::Ordering::Relaxed);
    let (mut argz, mut len) = create(&[b"a\0"]);
    FAIL_ALLOC.store(true, core::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        unsafe { argz_add(&mut argz, &mut len, c(b"bb\0")) },
        error(ENOMEM)
    );
    FAIL_ALLOC.store(false, core::sync::atomic::Ordering::Relaxed);
    // The failed append left the original vector intact.
    assert_eq!(unsafe { bytes(argz, len) }, b"a\0");
    free(argz.cast::<u8>());
}
