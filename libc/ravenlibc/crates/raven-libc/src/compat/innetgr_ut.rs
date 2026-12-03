// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `innetgr` tests: the FreeBSD local-file parser and membership rule.

use core::ptr;

use super::{Query, innetgr, lookup};

const DATABASE: &[u8] = b"# local netgroups\n\
engineering (alpha,bravo,example.org) (delta,,)\n\
all engineering (gamma,,) \\\n\
(echo,host.example.org,example.org)\n";

#[test]
fn innetgr_matches_a_literal_triple() {
    let query = Query {
        host: Some(b"alpha"),
        user: Some(b"bravo"),
        domain: Some(b"example.org"),
    };
    assert!(lookup(DATABASE, b"engineering", query));
}

#[test]
fn innetgr_rejects_a_mismatched_field() {
    let query = Query {
        host: Some(b"alpha"),
        user: Some(b"zulu"),
        domain: Some(b"example.org"),
    };
    assert!(!lookup(DATABASE, b"engineering", query));
}

#[test]
fn innetgr_walks_a_nested_group() {
    let query = Query {
        host: Some(b"gamma"),
        user: None,
        domain: None,
    };
    assert!(lookup(DATABASE, b"all", query));
}

#[test]
fn innetgr_joins_a_continued_line() {
    let query = Query {
        host: Some(b"echo"),
        user: Some(b"host.example.org"),
        domain: Some(b"example.org"),
    };
    assert!(lookup(DATABASE, b"all", query));
}

#[test]
fn innetgr_stops_a_group_cycle() {
    let query = Query::default();
    assert!(!lookup(b"a b\nb a\n", b"a", query));
}

#[test]
fn innetgr_rejects_a_null_group() {
    // SAFETY: the null group is the case under test; the other pointers are never read.
    assert_eq!(
        unsafe { innetgr(ptr::null(), ptr::null(), ptr::null(), ptr::null(),) },
        0
    );
}
