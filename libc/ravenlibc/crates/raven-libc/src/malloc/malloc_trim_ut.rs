// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `malloc_trim` C entry-point tests.

use super::*;

#[test]
fn malloc_trim_returns_a_c_boolean() {
    let result = malloc_trim(0);
    assert!(result == 0 || result == 1, "malloc_trim returned {result}");
}
