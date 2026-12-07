// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Tests for the K602 `utime`/`setfsuid` compatibility exports.

use super::*;

#[test]
fn setfsuid_unsupported_reports_enosys() {
    let _guard = crate::ffi::TestLock::acquire();
    crate::ffi::errno::set_raw(0);
    assert_eq!(setfsuid(0), u32::MAX, "the refused call reports failure");
    assert_eq!(
        crate::ffi::errno::get(),
        78,
        "the unsupported path reports ENOSYS, not ENOTSOCK"
    );
}
