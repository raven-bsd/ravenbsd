// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! `_getlong` big-endian test.

use super::*;

#[test]
fn reads_a_network_order_long() {
    // SAFETY: both literals have the four bytes the donor reads.
    unsafe {
        assert_eq!(_getlong(b"\x12\x34\x56\x78".as_ptr()), 0x1234_5678);
        assert_eq!(_getlong(b"\xde\xad\xbe\xef".as_ptr()), 0xdead_beef);
    }
}
