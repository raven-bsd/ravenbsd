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
fn setutxdb_accepts_the_three_databases_and_rejects_others() {
    assert!(setutxdb(UTXDB_ACTIVE));
    assert_eq!(selected_utxdb(), UTXDB_ACTIVE);
    assert!(setutxdb(UTXDB_LASTLOGIN));
    assert_eq!(selected_utxdb(), UTXDB_LASTLOGIN);
    assert!(setutxdb(UTXDB_LOG));
    assert_eq!(selected_utxdb(), UTXDB_LOG);
    assert!(!setutxdb(-1));
    assert!(!setutxdb(3));
    assert_eq!(selected_utxdb(), UTXDB_LOG);
}

#[test]
fn the_utmp_writers_are_stubs_over_the_empty_database() {
    login(b"line");
    assert_eq!(logout(b"ttyv0"), 0);
    logwtmp(b"ttyv0", b"user", b"host");
    updwtmp(b"/var/log/wtmp", b"record");
}
