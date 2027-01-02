// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S72 `/init` fixture: wall clock and entropy.
//!
//! 1. `CLOCK_GET(REALTIME)` twice: the epoch must be plausible (2001..2100) and non-decreasing.
//! 2. `CLOCK_SET` to a fixed epoch, then `CLOCK_GET` must not report earlier than it.
//! 3. `GETRANDOM` twice: full-length, not all-zero, and the two draws differ.
//!
//! Any regression prints `time-entropy: fail ...` and exits nonzero; the qtest case treats that
//! as a failure.

#![no_std]
#![no_main]

use raven_abi::errno::Errno;
use raven_abi::types::clock::Adjust;
use raven_abi::types::{Timespec, clock};
use raven_rt::entry;
use raven_rt::println;
use raven_rt::sys::{clock_adjust, clock_get, syscall1, syscall2, syscall3};

entry!(main);

/// `getrandom` syscall number (reviewer-assigned, S72; mirrors `basic::GETRANDOM`).
const GETRANDOM: usize = 0x08;
/// `clock_set` syscall number (reviewer-assigned, S72; mirrors `basic::CLOCK_SET`).
const CLOCK_SET: usize = 0x09;
/// `clock_adjust` raw seam.
const CLOCK_ADJUST: usize = 0x10;

/// A read-only user record for the failed-copyout regression.
static READ_ONLY_ADJUST: Adjust = Adjust {
    flags: clock::ADJUST_FREQUENCY,
    reserved: 0,
    offset_ns: 0,
    frequency_ppb: 1_234,
    old_offset_ns: 0,
    old_frequency_ppb: 0,
};

/// 2001-01-01.
const MIN_EPOCH: i64 = 978_307_200;
/// 2100-01-01.
const MAX_EPOCH: i64 = 4_102_444_800;
/// A fixed epoch for the `CLOCK_SET` round-trip.
const SET_EPOCH: i64 = 1_600_000_000;

fn main(_args: raven_rt::Args) -> i32 {
    // Wall clock: plausible and monotonic.
    let first = clock_get(clock::REALTIME);
    let second = clock_get(clock::REALTIME);
    let (first, second) = match (first, second) {
        (Ok(a), Ok(b)) => (a, b),
        _ => {
            println!("time-entropy: fail clock_get");
            return 1;
        }
    };
    if !(MIN_EPOCH..=MAX_EPOCH).contains(&first.tv_sec) {
        println!(
            "time-entropy: fail realtime implausible sec={}",
            first.tv_sec
        );
        return 1;
    }
    if second.tv_sec < first.tv_sec
        || (second.tv_sec == first.tv_sec && second.tv_nsec < first.tv_nsec)
    {
        println!("time-entropy: fail realtime went backwards");
        return 1;
    }
    println!("time-entropy: realtime ok sec={}", first.tv_sec);

    // CLOCK_SET round-trip.
    let target = Timespec {
        tv_sec: SET_EPOCH,
        tv_nsec: 0,
    };
    // SAFETY: `clock_set` reads one `Timespec` from the valid `&target` pointer.
    let set = unsafe {
        syscall2(
            CLOCK_SET,
            clock::REALTIME as usize,
            &target as *const Timespec as usize,
        )
    };
    if set != 0 {
        println!("time-entropy: fail clock_set returned {set}");
        return 1;
    }
    match clock_get(clock::REALTIME) {
        Ok(now) if now.tv_sec >= SET_EPOCH => println!("time-entropy: clock_set ok"),
        Ok(now) => {
            println!("time-entropy: fail clock_set readback sec={}", now.tv_sec);
            return 1;
        }
        Err(_) => {
            println!("time-entropy: fail clock_get after set");
            return 1;
        }
    }

    // CLOCK_ADJUST: query, set a small frequency, verify it, and clear it.
    let mut adjust = Adjust::default();
    if clock_adjust(&mut adjust).is_err()
        || adjust.old_offset_ns != 0
        || adjust.old_frequency_ppb != 0
    {
        println!("time-entropy: fail clock_adjust query");
        return 1;
    }
    adjust.flags = clock::ADJUST_FREQUENCY;
    adjust.frequency_ppb = 1_000;
    if clock_adjust(&mut adjust).is_err() {
        println!("time-entropy: fail clock_adjust set frequency");
        return 1;
    }
    let mut query = Adjust::default();
    if clock_adjust(&mut query).is_err() || query.old_frequency_ppb != 1_000 {
        println!("time-entropy: fail clock_adjust readback");
        return 1;
    }
    query.flags = clock::ADJUST_FREQUENCY;
    query.frequency_ppb = 0;
    if clock_adjust(&mut query).is_err() || query.old_frequency_ppb != 1_000 {
        println!("time-entropy: fail clock_adjust clear");
        return 1;
    }
    let mut invalid = Adjust {
        flags: 0x80,
        ..Adjust::default()
    };
    if !matches!(clock_adjust(&mut invalid), Err(Errno::EINVAL)) {
        println!("time-entropy: fail clock_adjust invalid flags");
        return 1;
    }

    // Pending slew is replaced cleanly and survives frequency changes; CLOCK_SET
    // cancels the slew while preserving learned frequency.
    let mut phase = Adjust {
        flags: clock::ADJUST_OFFSET | clock::ADJUST_FREQUENCY,
        offset_ns: 10_000_000,
        frequency_ppb: 1_000,
        ..Adjust::default()
    };
    if clock_adjust(&mut phase).is_err() {
        println!("time-entropy: fail clock_adjust phase set");
        return 1;
    }
    let mut pending = Adjust::default();
    if clock_adjust(&mut pending).is_err()
        || pending.old_offset_ns <= 0
        || pending.old_offset_ns > 10_000_000
        || pending.old_frequency_ppb != 1_000
    {
        println!("time-entropy: fail clock_adjust pending query");
        return 1;
    }
    let cancel = Timespec {
        tv_sec: SET_EPOCH + 1,
        tv_nsec: 0,
    };
    // SAFETY: `clock_set` reads one `Timespec` from the valid `&cancel` pointer.
    let stepped = unsafe {
        syscall2(
            CLOCK_SET,
            clock::REALTIME as usize,
            &cancel as *const Timespec as usize,
        )
    };
    if stepped != 0 {
        println!("time-entropy: fail clock_adjust cancellation step");
        return 1;
    }
    let mut cancelled = Adjust::default();
    if clock_adjust(&mut cancelled).is_err()
        || cancelled.old_offset_ns != 0
        || cancelled.old_frequency_ppb != 1_000
    {
        println!("time-entropy: fail clock_adjust phase cancellation");
        return 1;
    }
    let mut clear = Adjust {
        flags: clock::ADJUST_FREQUENCY,
        frequency_ppb: 0,
        ..Adjust::default()
    };
    if clock_adjust(&mut clear).is_err() || clear.old_frequency_ppb != 1_000 {
        println!("time-entropy: fail clock_adjust phase clear");
        return 1;
    }

    // A failed result copyout must not apply the requested frequency.
    // SAFETY: the kernel accepts a read-only user record long enough for `Adjust`,
    // then rejects the result copyout with EFAULT.
    let readonly = unsafe { syscall1(CLOCK_ADJUST, &READ_ONLY_ADJUST as *const Adjust as usize) };
    if Errno::from_ret(readonly) != Err(Errno::EFAULT) {
        println!("time-entropy: fail clock_adjust readonly copyout");
        return 1;
    }
    let mut unchanged = Adjust::default();
    if clock_adjust(&mut unchanged).is_err() || unchanged.old_frequency_ppb != 0 {
        println!("time-entropy: fail clock_adjust copyout mutated clock");
        return 1;
    }
    println!("time-entropy: clock_adjust ok");

    // GETRANDOM.
    let mut first_draw = [0u8; 32];
    let mut second_draw = [0u8; 32];
    // SAFETY: `getrandom` writes at most the buffer length into the valid mutable buffers.
    let n1 = unsafe {
        syscall3(
            GETRANDOM,
            first_draw.as_mut_ptr() as usize,
            first_draw.len(),
            0,
        )
    };
    // SAFETY: `getrandom` writes at most the buffer length into the valid mutable buffer.
    let n2 = unsafe {
        syscall3(
            GETRANDOM,
            second_draw.as_mut_ptr() as usize,
            second_draw.len(),
            0,
        )
    };
    if n1 != first_draw.len() as isize || n2 != second_draw.len() as isize {
        println!("time-entropy: fail getrandom short n1={n1} n2={n2}");
        return 1;
    }
    if first_draw.iter().all(|&byte| byte == 0) {
        println!("time-entropy: fail getrandom all-zero");
        return 1;
    }
    if first_draw == second_draw {
        println!("time-entropy: fail getrandom repeated");
        return 1;
    }
    println!("time-entropy: getrandom ok");

    println!("time-entropy: ok");
    0
}
