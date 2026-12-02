// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the shell stdio Env's thread seam.

use super::*;

#[test]
fn tid_fallback_is_nonzero() {
    assert_eq!(nonzero_tid(0), 1);
    assert_eq!(nonzero_tid(1), 1);
    assert_eq!(nonzero_tid(0x1234), 0x1234);
}

#[test]
fn threaded_uses_the_thread_state_gate() {
    assert_eq!(
        ShellEnv.threaded(),
        raven_libc_thread::sync::lock::threaded()
    );
}

#[test]
fn random_suffix_is_not_the_old_counter_lcg_sequence() {
    // These are the exact first two suffixes the removed counter/LCG produced.
    let old_first = b"op6rc1";
    let old_second = b"ro5m3c";
    let mut first = [0u8; 6];
    ShellEnv.random_suffix(&mut first);
    assert_ne!(&first, old_first);
    let mut second = [0u8; 6];
    ShellEnv.random_suffix(&mut second);
    assert_ne!(&second, old_second);
    assert_ne!(first, second);
}

#[test]
fn suffix_maps_uniform_draws_to_the_donor_alphabet() {
    let mut out = [0u8; 6];
    // 62 is the first accepted draw whose modulo is 0; uniform_with(62) rejects 0..3.
    let mut script = [62u32, 9, 10, 35, 36, 61].into_iter();
    suffix_with(&mut out, &mut || script.next().unwrap_or(61));
    assert_eq!(out, *b"09AZaz");
}

#[test]
fn suffix_rejects_draws_below_the_uniform_boundary() {
    let mut out = [0u8; 6];
    let mut calls = 0u32;
    let mut script = [0u32, 4].into_iter();
    suffix_with(&mut out, &mut || {
        calls += 1;
        script.next().unwrap_or(61)
    });
    // The first slot rejects 0 (below 2^32 % 62 == 4) and accepts 4.
    assert_eq!(calls, 7);
    assert_eq!(out, *b"4zzzzz");
}
