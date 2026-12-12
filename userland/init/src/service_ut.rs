// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the standard service descriptor map.

use super::service_fdmap;

#[test]
fn without_a_log_all_three_descriptors_use_null() {
    assert_eq!(
        service_fdmap(Some(0x10), None),
        [(0, 0x10), (1, 0x10), (2, 0x10)]
    );
}

#[test]
fn a_readiness_file_becomes_the_stderr_descriptor() {
    assert_eq!(
        service_fdmap(Some(0x10), Some(0x20)),
        [(0, 0x10), (1, 0x10), (2, 0x20)]
    );
}

#[test]
fn a_failed_log_open_still_gives_the_child_a_stderr() {
    assert_eq!(
        service_fdmap(Some(0x10), None),
        [(0, 0x10), (1, 0x10), (2, 0x10)]
    );
}

#[test]
fn a_missing_null_device_leaves_only_the_log_descriptor() {
    assert_eq!(service_fdmap(None, Some(0x20)), [(2, 0x20)]);
}
