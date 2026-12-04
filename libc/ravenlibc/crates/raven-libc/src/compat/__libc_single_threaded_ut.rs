// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the `__libc_single_threaded` shell storage.

use super::get;

#[test]
fn single_threaded_flag_starts_zero() {
    // Zero is the always-safe answer: the process may be multi-threaded.
    assert_eq!(get(), 0);
}
