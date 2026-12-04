// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the syscall name and path-source table.

use super::*;

#[test]
fn the_path_syscalls_name_their_path_argument() {
    assert_eq!(path_source(0x61), PathSource::Arg(0));
    assert_eq!(path_source(0x6a), PathSource::ExecRequest);
    assert_eq!(path_source(0x0d), PathSource::Arg(0));
}

#[test]
fn a_non_path_syscall_has_no_path_source() {
    assert_eq!(path_source(0x62), PathSource::None);
    assert_eq!(path_source(0x02), PathSource::None);
}

#[test]
fn the_names_are_the_native_abi_names() {
    assert_eq!(name(0x01), "exit");
    assert_eq!(name(0x61), "open");
    assert_eq!(name(0x6a), "execve");
    assert_eq!(name(0x6b), "pread");
    assert_eq!(name(0x100), "pager_supply");
}

#[test]
fn an_unknown_number_is_not_invented() {
    assert_eq!(info(0x7f), None);
    assert_eq!(name(0x7f), "unknown");
    assert_eq!(path_source(0x7f), PathSource::None);
}

#[test]
fn every_entry_is_unique_and_sorted() {
    let mut previous = 0u32;
    for info in SYSCALLS {
        assert!(
            info.number > previous,
            "syscall {} is duplicated or out of order",
            info.number
        );
        previous = info.number;
    }
}

#[test]
fn the_record_path_is_bounded() {
    assert_eq!(crate::ring::PATH_BYTES, 64);
    assert_eq!(crate::ring::PATH_TRUNCATED, 1);
    assert_eq!(crate::ring::PATH_FAULT, 2);
}
