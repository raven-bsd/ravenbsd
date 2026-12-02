// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use raven_libc_abi::generated::resource::{RLIMIT_CPU, RLIMIT_NOFILE};

#[test]
fn nofile_selector_mirrors_the_effective_limits() {
    assert_eq!(nofile_mirror(RLIMIT_NOFILE, 10, 10), Some((10, 10)));
    assert_eq!(nofile_mirror(RLIMIT_CPU, 10, 10), None);
}

#[test]
fn infinite_nofile_clamps_to_the_table_word() {
    assert_eq!(
        nofile_mirror(RLIMIT_NOFILE, u64::MAX, u64::MAX),
        Some((u32::MAX, u32::MAX))
    );
}
