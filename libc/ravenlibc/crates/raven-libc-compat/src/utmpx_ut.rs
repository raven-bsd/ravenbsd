// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `utmpx` stub tests.

#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::byte_char_slices,
    clippy::field_reassign_with_default,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]

use super::*;

#[test]
fn enumerators_return_none() {
    setutxent();
    assert!(getutxent().is_none());
    assert!(getutxid(b"x").is_none());
    assert!(getutxline(b"x").is_none());
    endutxent();
}

#[test]
fn pututxline_returns_its_argument() {
    let line = b"ttyv0";
    assert_eq!(pututxline(line), line);
    assert!(pututxline_is_noop());
}

#[test]
fn legacy_utmp_names_match_the_utmpx_stubs() {
    setutent();
    assert!(getutent().is_none());
    assert!(getutline(b"ttyv0").is_none());
    endutent();
    let line = b"ttyv0";
    assert_eq!(pututline(line), line);
}

#[test]
fn updwtmpx_is_a_no_op() {
    updwtmpx(b"/var/run/utmpx", b"line");
}

#[test]
fn utmpname_accepts_a_plain_path() {
    assert!(utmp_name(b"/var/run/utmp"));
    assert_eq!(utmp_file(), b"/var/run/utmp");
}

#[test]
fn utmpname_rejects_the_utmpx_spelling() {
    // NetBSD: the legacy utmp database name must not end in `x`.
    assert!(!utmp_name(b"/var/run/utmpx"));
}

#[test]
fn utmpname_rejects_an_overlong_name() {
    let mut long = vec![b'a'; 1200];
    long[0] = b'/';
    assert!(!utmp_name(&long));
}
