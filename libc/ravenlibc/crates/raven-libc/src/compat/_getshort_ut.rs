// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `_getshort` big-endian test.

use super::*;

#[test]
fn reads_a_network_order_short() {
    // SAFETY: both literals have the two bytes the donor reads.
    unsafe {
        assert_eq!(_getshort(b"\x12\x34".as_ptr()), 0x1234);
        assert_eq!(_getshort(b"\xff\x00".as_ptr()), 0xff00);
    }
}
