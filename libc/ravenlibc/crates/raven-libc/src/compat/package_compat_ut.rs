// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Unit tests for the package-compatibility exports.

use super::__raven_va_ulimit;
use crate::compat::directio::directio;
use crate::compat::getdtablecount::getdtablecount;
use crate::compat::getpagesizes::getpagesizes;
use crate::compat::package_single_threaded::__libc_single_threaded;

#[test]
fn the_single_threaded_flag_starts_clear() {
    // SAFETY: the test reads the shell data symbol without a concurrent writer.
    assert_eq!(unsafe { __libc_single_threaded }, 0);
}

#[test]
fn getpagesizes_fills_one_entry() {
    let mut pages = [0usize; 2];
    // SAFETY: the array is writable for two entries.
    let count = unsafe { getpagesizes(pages.as_mut_ptr(), 2) };
    assert_eq!(count, 1);
    // SAFETY: `getpagesize` is a pure target constant.
    let expected = unsafe { crate::p1c_exports::getpagesize() } as usize;
    assert_eq!(pages[0], expected);
    assert_eq!(pages[1], 0);
}

#[test]
fn getdtablecount_is_non_negative() {
    assert!(getdtablecount() >= 0);
}

#[test]
fn directio_rejects_an_unknown_advice() {
    assert_eq!(directio(0, 99), -1);
}

#[test]
fn ulimit_rejects_an_unknown_command() {
    let mut scratch = 0u64;
    // SAFETY: this branch only reads the command; the list pointer is scratch storage.
    let value = unsafe { __raven_va_ulimit(99, (&mut scratch as *mut u64).cast()) };
    assert_eq!(value, -1);
}
