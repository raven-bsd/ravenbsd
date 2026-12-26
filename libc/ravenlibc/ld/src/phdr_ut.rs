// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

fn aliases(values: &[&[u8]]) -> ([Name; 8], usize) {
    let mut names = [Name::empty(); 8];
    let mut count = 0;
    for value in values {
        if let Some(name) = Name::new(value) {
            names[count] = name;
            count += 1;
        }
    }
    (names, count)
}

#[test]
fn the_main_object_keeps_its_empty_name() {
    let (names, count) = aliases(&[b"", b"libc.so.1"]);
    assert!(dlpi_name(&names, count, true).is_null());
}

#[test]
fn the_main_object_reports_its_first_alias() {
    let (names, count) = aliases(&[b"/usr/bin/prog", b"alias"]);
    assert_eq!(dlpi_name(&names, count, true), names[0].as_bytes().as_ptr());
}

#[test]
fn a_non_main_object_skips_the_empty_primary_alias() {
    let (names, count) = aliases(&[b"", b"libc.so.1"]);
    assert_eq!(
        dlpi_name(&names, count, false),
        names[1].as_bytes().as_ptr()
    );
}

#[test]
fn a_non_main_object_keeps_its_named_first_alias() {
    let (names, count) = aliases(&[b"/usr/lib/libplug.so"]);
    assert_eq!(
        dlpi_name(&names, count, false),
        names[0].as_bytes().as_ptr()
    );
}

#[test]
fn an_object_without_aliases_reports_null() {
    let names = [Name::empty(); 8];
    assert!(dlpi_name(&names, 0, false).is_null());
    assert!(dlpi_name(&names, 0, true).is_null());
}
