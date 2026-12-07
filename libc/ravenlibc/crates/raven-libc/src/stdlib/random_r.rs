// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! The GNU reentrant `random` family: `random_r`, `srandom_r`, `initstate_r`
//! and `setstate_r`.
//!
//! The state machine is the Park-Miller seeding plus the trinomial additive
//! feedback generator that Raven already carries in `raven-libc-stdlib`
//! (transpiled from NetBSD `common/lib/libc/stdlib/random.c`). This module is
//! the C ABI over the GNU `struct random_data` contract: the caller owns the
//! state array, `state` points at the first value, and `state[-1]` carries the
//! type word multiplexed with the rear-pointer offset for `setstate_r`. The
//! pointer/offset rules were read from glibc `stdlib/random_r.c`
//! (LGPL-2.1+) and gnulib `random_r.c` (GPL-3.0+) for behaviour only; the
//! implementation is original Rust over the BSD generator.

#![allow(clippy::arithmetic_side_effects, clippy::indexing_slicing)]
// RavenBSD: the state words and pointer offsets are the C `int32_t` arithmetic of
// the donor contract; these operations wrap by definition.

use core::ffi::{c_char, c_int};

use raven_libc_abi::errno::Errno;

/// The linear congruential generator.
const TYPE_0: c_int = 0;
/// The number of generator types.
const MAX_TYPES: c_int = 5;
/// Polynomial degrees, indexed by type.
const DEGREES: [c_int; 5] = [0, 7, 15, 31, 63];
/// Separations, indexed by type.
const SEPS: [c_int; 5] = [0, 3, 1, 3, 1];
/// The minimum byte count for each type.
const BREAKS: [usize; 5] = [8, 32, 64, 128, 256];

/// The GNU `struct random_data`.
#[repr(C)]
pub struct RandomData {
    /// Front pointer into the state array.
    pub fptr: *mut i32,
    /// Rear pointer into the state array.
    pub rptr: *mut i32,
    /// The state array; `state[-1]` is the type/rear word.
    pub state: *mut i32,
    /// One of the generator types.
    pub rand_type: c_int,
    /// Polynomial degree.
    pub rand_deg: c_int,
    /// Separation between the pointers.
    pub rand_sep: c_int,
    /// One past the last state word.
    pub end_ptr: *mut i32,
}

/// Report `EINVAL` and return the failure value.
fn invalid() -> c_int {
    crate::ffi::errno::set(Errno::from_generated(raven_libc_abi::errno::EINVAL));
    -1
}

/// Read one state word; the caller's array may be only byte aligned.
///
/// # Safety
/// `word` points to one readable `int32_t`.
unsafe fn read_word(word: *const i32) -> i32 {
    // SAFETY: the caller's pointer contract.
    unsafe { core::ptr::read_unaligned(word) }
}

/// Write one state word; the caller's array may be only byte aligned.
///
/// # Safety
/// `word` points to one writable `int32_t`.
unsafe fn write_word(word: *mut i32, value: i32) {
    // SAFETY: the caller's pointer contract.
    unsafe { core::ptr::write_unaligned(word, value) }
}

/// The distance between two state pointers, in words.
fn word_distance(later: *mut i32, earlier: *mut i32) -> c_int {
    let bytes = (later as isize).wrapping_sub(earlier as isize);
    c_int::try_from(bytes / 4).unwrap_or(0)
}

/// `srandom_r`.
///
/// # Safety
/// `data` is a live `struct random_data` whose `state` has `rand_deg` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn srandom_r(seed: u32, data: *mut RandomData) -> c_int {
    if data.is_null() {
        return invalid();
    }
    // SAFETY: the caller's struct.
    let data = unsafe { &mut *data };
    let generator = data.rand_type;
    if !(0..MAX_TYPES).contains(&generator) || data.state.is_null() {
        return invalid();
    }
    let seed = if seed == 0 { 1 } else { seed };
    // SAFETY: `state[0]` is the first state word.
    unsafe { write_word(data.state, seed as i32) };
    if generator == TYPE_0 {
        return 0;
    }
    let degree = data.rand_deg;
    let mut word = i64::from(seed);
    let mut index: isize = 1;
    while index < isize::try_from(degree).unwrap_or(0) {
        let hi = word / 127_773;
        let lo = word % 127_773;
        word = 16_807 * lo - 2_836 * hi;
        if word < 0 {
            word += 0x7fff_ffff;
        }
        // SAFETY: `index < rand_deg`, so the slot is in the caller's array.
        unsafe { write_word(data.state.offset(index), word as i32) };
        index += 1;
    }
    // SAFETY: `rand_sep < rand_deg` for every non-trivial type.
    data.fptr = unsafe { data.state.add(usize::try_from(data.rand_sep).unwrap_or(0)) };
    data.rptr = data.state;
    let mut discarded = 0;
    while discarded < degree.saturating_mul(10) {
        let mut value = 0i32;
        // SAFETY: the pointers were just set inside the state array.
        let _ = unsafe { random_r(data, &mut value) };
        discarded += 1;
    }
    0
}

/// `random_r`.
///
/// # Safety
/// `data` is a live initialised `struct random_data`; `result` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn random_r(data: *mut RandomData, result: *mut i32) -> c_int {
    if data.is_null() || result.is_null() {
        return invalid();
    }
    // SAFETY: the caller's struct and output.
    let data = unsafe { &mut *data };
    if data.state.is_null() {
        return invalid();
    }
    if data.rand_type == TYPE_0 {
        // SAFETY: `state[0]` is the first state word.
        let previous = unsafe { read_word(data.state) } as u32;
        let next = previous.wrapping_mul(1_103_515_245).wrapping_add(12_345) & 0x7fff_ffff;
        // SAFETY: `state[0]` is the first state word.
        unsafe { write_word(data.state, next as i32) };
        // SAFETY: the caller's output pointer.
        unsafe { *result = next as i32 };
        return 0;
    }
    if data.fptr.is_null() || data.rptr.is_null() || data.end_ptr.is_null() {
        return invalid();
    }
    let front = data.fptr;
    let rear = data.rptr;
    let end = data.end_ptr;
    // SAFETY: the front/rear pointers were set by `initstate_r`/`setstate_r`.
    let sum = unsafe { read_word(front) as u32 }.wrapping_add(unsafe { read_word(rear) } as u32);
    // SAFETY: the front pointer is inside the state array.
    unsafe { write_word(front, sum as i32) };
    // SAFETY: the caller's output pointer.
    unsafe { *result = (sum >> 1) as i32 };
    let mut next_front = front.wrapping_add(1);
    let mut next_rear = rear.wrapping_add(1);
    if next_front as usize >= end as usize {
        next_front = data.state;
    } else if next_rear as usize >= end as usize {
        next_rear = data.state;
    }
    data.fptr = next_front;
    data.rptr = next_rear;
    0
}

/// Store the type/rear word the way `setstate_r` reads it back.
///
/// # Safety
/// `state` points at the first value and `state[-1]` is writable.
unsafe fn store_type_word(data: &RandomData) {
    let encoded = if data.rand_type == TYPE_0 {
        TYPE_0
    } else {
        MAX_TYPES
            .saturating_mul(word_distance(data.rptr, data.state))
            .saturating_add(data.rand_type)
    };
    if data.state.is_null() {
        return;
    }
    // SAFETY: the caller owns the word before the state array.
    unsafe { write_word(data.state.offset(-1), encoded) };
}

/// `initstate_r`.
///
/// # Safety
/// `state` is a writable `size`-byte buffer; `data` is a live struct.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn initstate_r(
    seed: u32,
    state: *mut c_char,
    size: usize,
    data: *mut RandomData,
) -> c_int {
    if state.is_null() || data.is_null() {
        return invalid();
    }
    // SAFETY: the caller's struct.
    let data = unsafe { &mut *data };
    if !data.state.is_null() {
        // SAFETY: the previous state array belongs to the caller and is writable.
        unsafe { store_type_word(data) };
    }
    let generator = if size >= BREAKS[3] {
        if size < BREAKS[4] { 3 } else { 4 }
    } else if size < BREAKS[1] {
        if size < BREAKS[0] {
            return invalid();
        }
        0
    } else if size < BREAKS[2] {
        1
    } else {
        2
    };
    let degree = DEGREES[usize::try_from(generator).unwrap_or(0)];
    let separation = SEPS[usize::try_from(generator).unwrap_or(0)];
    data.rand_type = generator;
    data.rand_deg = degree;
    data.rand_sep = separation;
    // SAFETY: the caller's buffer is at least `size >= BREAK_0` bytes.
    let first = unsafe { state.cast::<i32>().add(1) };
    // SAFETY: `degree < size / 4` for the selected type.
    data.end_ptr = unsafe { first.add(usize::try_from(degree).unwrap_or(0)) };
    data.state = first;
    // SAFETY: the state and end pointers are set.
    if unsafe { srandom_r(seed, data) } != 0 {
        return invalid();
    }
    // SAFETY: the state array belongs to the caller.
    unsafe { store_type_word(data) };
    0
}

/// `setstate_r`.
///
/// # Safety
/// `state` is a state array previously written by `initstate_r`; `data` is live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setstate_r(state: *mut c_char, data: *mut RandomData) -> c_int {
    if state.is_null() || data.is_null() {
        return invalid();
    }
    // SAFETY: the caller's struct.
    let data = unsafe { &mut *data };
    // SAFETY: the caller's state array; element 0 carries the type/rear word.
    let first = unsafe { state.cast::<i32>().add(1) };
    if !data.state.is_null() {
        // SAFETY: the previous state array belongs to the caller and is writable.
        unsafe { store_type_word(data) };
    }
    // SAFETY: `first[-1]` is the type/rear word the caller's array carries.
    let encoded = unsafe { read_word(first.offset(-1)) } as u32;
    let generator = c_int::try_from(encoded % u32::try_from(MAX_TYPES).unwrap_or(1)).unwrap_or(0);
    data.rand_type = generator;
    data.rand_deg = DEGREES[usize::try_from(generator).unwrap_or(0)];
    data.rand_sep = SEPS[usize::try_from(generator).unwrap_or(0)];
    if generator != TYPE_0 {
        let rear = c_int::try_from(encoded / u32::try_from(MAX_TYPES).unwrap_or(1)).unwrap_or(0);
        let offset = rear.saturating_add(data.rand_sep) % data.rand_deg.max(1);
        // SAFETY: the rear and front offsets are inside the caller's array.
        unsafe {
            data.rptr = first.add(usize::try_from(rear).unwrap_or(0));
            data.fptr = first.add(usize::try_from(offset).unwrap_or(0));
        }
    }
    data.state = first;
    // SAFETY: the state array has `rand_deg` words after `first`.
    data.end_ptr = unsafe { first.add(usize::try_from(data.rand_deg).unwrap_or(0)) };
    0
}

#[cfg(test)]
#[path = "random_r_ut.rs"]
mod tests;
