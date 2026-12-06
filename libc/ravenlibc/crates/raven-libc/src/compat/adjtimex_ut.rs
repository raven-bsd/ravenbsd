// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `adjtimex`/`ntp_adjtime` shell tests: both must report the missing kernel primitive as
//! `ENOSYS`, never a silent success.

use super::*;

#[test]
fn adjtimex_reports_enosys_without_touching_the_timex() {
    let mut timex = [0xa5u8; 128];
    let before = timex;
    // SAFETY: `timex` is a live 128-byte buffer large enough for `struct timex`; the shell
    // must not dereference it at all.
    let result = unsafe { adjtimex(timex.as_mut_ptr().cast()) };
    assert_eq!(result, -1);
    assert_eq!(crate::ffi::errno::get(), raven_libc_abi::errno::ENOSYS);
    assert_eq!(
        timex, before,
        "the ENOSYS contract must not write the timex"
    );
}

#[test]
fn ntp_adjtime_reports_enosys_without_touching_the_timex() {
    let mut timex = [0x5au8; 128];
    let before = timex;
    // SAFETY: `timex` is a live 128-byte buffer large enough for `struct timex`; the shell
    // must not dereference it at all.
    let result = unsafe { ntp_adjtime(timex.as_mut_ptr().cast()) };
    assert_eq!(result, -1);
    assert_eq!(crate::ffi::errno::get(), raven_libc_abi::errno::ENOSYS);
    assert_eq!(
        timex, before,
        "the ENOSYS contract must not write the timex"
    );
}
