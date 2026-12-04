// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2000 The NetBSD Foundation, Inc.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! Donor-table tests for `fmtcheck`.

use std::ffi::CString;

use super::*;
use crate::stdio::fmtcheck_alias::fmtcheck;

fn c_string(text: &str) -> CString {
    CString::new(text).unwrap()
}

fn check(first: &str, second: &str) -> bool {
    let f1 = c_string(first);
    let f2 = c_string(second);
    let result = unsafe { __fmtcheck(f1.as_ptr(), f2.as_ptr()) };
    if result == f1.as_ptr() {
        true
    } else if result == f2.as_ptr() {
        false
    } else {
        panic!("fmtcheck returned neither input")
    }
}

fn alias_check(first: &str, second: &str) -> bool {
    let f1 = c_string(first);
    let f2 = c_string(second);
    let direct = unsafe { __fmtcheck(f1.as_ptr(), f2.as_ptr()) };
    let alias = unsafe { fmtcheck(f1.as_ptr(), f2.as_ptr()) };
    assert_eq!(direct, alias);
    alias == f1.as_ptr()
}

#[test]
fn null_first_returns_second() {
    let f2 = c_string("%d");
    let result = unsafe { __fmtcheck(core::ptr::null(), f2.as_ptr()) };
    assert_eq!(result, f2.as_ptr());
}

#[test]
fn null_second_returns_second() {
    let f1 = c_string("%d");
    let result = unsafe { __fmtcheck(f1.as_ptr(), core::ptr::null()) };
    assert!(result.is_null());
}

#[test]
fn identical_formats_return_first() {
    assert!(check("%d", "%d"));
    assert!(check("plain text", "plain text"));
    assert!(check("", ""));
    assert!(check("%5.3ld", "%5.3ld"));
}

#[test]
fn conversion_mismatch_returns_second() {
    assert!(!check("%d", "%s"));
    assert!(!check("%s", "%d"));
    assert!(!check("%c", "%s"));
}

#[test]
fn width_and_precision_are_ignored() {
    assert!(check("%5d", "%10d"));
    assert!(check("%.5d", "%.10d"));
    assert!(!check("%*d", "%d"));
    assert!(!check("%.*f", "%.10f"));
    assert!(check("%*d", "%*d"));
    assert!(check("%.*f", "%.*f"));
    assert!(check("%-+ #0d", "%d"));
}

#[test]
fn length_modifiers_select_the_argument_class() {
    assert!(!check("%ld", "%d"));
    assert!(!check("%lld", "%ld"));
    assert!(!check("%jd", "%d"));
    assert!(!check("%td", "%ld"));
    assert!(!check("%zu", "%d"));
    assert!(check("%qd", "%lld"));
    assert!(check("%hd", "%d"));
    assert!(check("%hhd", "%hd"));
    assert!(check("%lf", "%f"));
    assert!(!check("%Lf", "%f"));
    assert!(check("%le", "%e"));
}

#[test]
fn wide_conversions_are_classes() {
    assert!(check("%lc", "%C"));
    assert!(check("%ls", "%S"));
    assert!(!check("%lc", "%c"));
    assert!(!check("%ls", "%s"));
}

#[test]
fn pointer_conversion_is_long_in_the_freebsd_donor() {
    assert!(check("%p", "%lx"));
    assert!(!check("%p", "%d"));
    assert!(!check("%lp", "%lp"));
}

#[test]
fn integer_n_variants_are_pointer_classes() {
    assert!(check("%n", "%n"));
    assert!(!check("%hhn", "%n"));
    assert!(!check("%zn", "%tn"));
    assert!(!check("%ln", "%qn"));
}

#[test]
fn malformed_tails_return_second() {
    assert!(!check("%", "%"));
    assert!(!check("%l", "%l"));
    assert!(!check("%.5", "%.5"));
    assert!(!check("%.", "%."));
    assert!(!check("%*", "%*"));
    assert!(!check("value=%", "value=%"));
    assert!(!check("value=%l", "value=%l"));
}

#[test]
fn donor_fallback_identities() {
    // f1 exhausted: the donor returns f1 without checking the rest of f2.
    assert!(check("plain", "%d %s"));
    // f2 exhausted before f1: the types differ at DONE.
    assert!(!check("%d", "plain"));
    // %% is skipped, the trailing letters are literals.
    assert!(check("%%", "%%"));
    assert!(check("%%d", "%%s"));
    // The old BSD uppercase aliases are LONG classes in this donor.
    assert!(check("%D", "%ld"));
    assert!(alias_check("%d", "%d"));
    assert!(!alias_check("%d", "%s"));
}
