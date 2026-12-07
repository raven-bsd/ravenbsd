// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `random_r`/`srandom_r`/`initstate_r`/`setstate_r` tests.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::undocumented_unsafe_blocks
)]
// RavenBSD: the state words and pointer offsets are the C `int32_t` arithmetic of
// the donor contract; these operations wrap by definition.

use super::*;

fn fresh() -> RandomData {
    RandomData {
        fptr: core::ptr::null_mut(),
        rptr: core::ptr::null_mut(),
        state: core::ptr::null_mut(),
        rand_type: 0,
        rand_deg: 0,
        rand_sep: 0,
        end_ptr: core::ptr::null_mut(),
    }
}

fn sequence(seed: u32) -> Vec<i32> {
    let mut storage = [0i32; 33];
    let mut data = fresh();
    // SAFETY: `storage` is 132 writable bytes and `data` is a live struct.
    assert_eq!(
        unsafe { initstate_r(seed, storage.as_mut_ptr().cast(), 128, &mut data) },
        0
    );
    let mut values = Vec::new();
    for _ in 0..50 {
        let mut value = 0i32;
        // SAFETY: `data` was initialised by `initstate_r`.
        assert_eq!(unsafe { random_r(&mut data, &mut value) }, 0);
        values.push(value);
    }
    values
}

#[test]
fn initstate_r_selects_the_default_generator() {
    let mut storage = [0i32; 33];
    let mut data = fresh();
    // SAFETY: `storage` is 132 writable bytes and `data` is a live struct.
    assert_eq!(
        unsafe { initstate_r(1, storage.as_mut_ptr().cast(), 128, &mut data) },
        0
    );
    assert_eq!(data.rand_type, 3);
    assert_eq!(data.rand_deg, 31);
    assert_eq!(data.rand_sep, 3);
    assert!(!data.fptr.is_null() && !data.rptr.is_null() && !data.end_ptr.is_null());
}

#[test]
fn random_r_is_deterministic_and_seed_dependent() {
    assert_eq!(sequence(42), sequence(42));
    assert_ne!(sequence(1), sequence(2));
}

#[test]
fn random_r_values_are_31_bit_and_spread() {
    let values = sequence(7);
    assert!(values.iter().all(|value| (0..=0x7fff_ffff).contains(value)));
    let big = values.iter().filter(|value| **value > 0x3fff_ffff).count();
    assert!(big > 0 && big < values.len());
}

#[test]
fn the_trivial_generator_uses_the_congruential_step() {
    let mut storage = [0i32; 2];
    let mut data = fresh();
    // SAFETY: `storage` is 8 writable bytes and `data` is a live struct.
    assert_eq!(
        unsafe { initstate_r(1, storage.as_mut_ptr().cast(), 8, &mut data) },
        0
    );
    assert_eq!(data.rand_type, 0);
    let mut value = 0i32;
    // SAFETY: `data` was initialised by `initstate_r`.
    assert_eq!(unsafe { random_r(&mut data, &mut value) }, 0);
    assert_eq!(value, 1_103_527_590);
}

#[test]
fn setstate_r_restores_a_snapshot() {
    let mut storage = [0i32; 33];
    let mut data = fresh();
    // SAFETY: `storage` is 132 writable bytes and `data` is a live struct.
    assert_eq!(
        unsafe { initstate_r(9, storage.as_mut_ptr().cast(), 128, &mut data) },
        0
    );
    // `random_r` advances the pointers but never rewrites the type word, so a
    // snapshot is consistent only at the state `initstate_r`/`setstate_r` saved.
    let snapshot = storage;
    let mut expected = 0i32;
    // SAFETY: `data` was initialised by `initstate_r`.
    assert_eq!(unsafe { random_r(&mut data, &mut expected) }, 0);
    // SAFETY: `snapshot` is the state array `initstate_r` filled.
    assert_eq!(
        unsafe { setstate_r(snapshot.as_ptr().cast_mut().cast(), &mut data) },
        0
    );
    let mut restored = 0i32;
    // SAFETY: `data` now points into the snapshot.
    assert_eq!(unsafe { random_r(&mut data, &mut restored) }, 0);
    assert_eq!(restored, expected);
    assert_eq!(restored, sequence(9)[0]);
}

#[test]
fn invalid_arguments_report_einval() {
    let mut data = fresh();
    let mut storage = [0i32; 33];
    // SAFETY: the null/invalid cases are the point of the test.
    unsafe {
        assert_eq!(initstate_r(1, core::ptr::null_mut(), 128, &mut data), -1);
        assert_eq!(crate::ffi::errno::get(), 22);
        assert_eq!(
            initstate_r(1, storage.as_mut_ptr().cast(), 7, &mut data),
            -1
        );
        assert_eq!(crate::ffi::errno::get(), 22);
        let mut value = 0i32;
        assert_eq!(random_r(core::ptr::null_mut(), &mut value), -1);
        assert_eq!(crate::ffi::errno::get(), 22);
        assert_eq!(srandom_r(1, core::ptr::null_mut()), -1);
        assert_eq!(crate::ffi::errno::get(), 22);
        assert_eq!(setstate_r(core::ptr::null_mut(), &mut data), -1);
        assert_eq!(crate::ffi::errno::get(), 22);
    }
}
