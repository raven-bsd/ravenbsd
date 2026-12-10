// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

//! Collation tests.

use super::*;

#[test]
fn strcoll_is_unsigned_byte_order() {
    assert_eq!(strcoll(b"abc", b"abc"), 0);
    assert!(strcoll(b"abc", b"abd") < 0);
    assert!(strcoll(b"a", b"ab") < 0);
    assert!(strcoll(&[0xff], &[0x01]) > 0);
}

#[test]
fn strxfrm_copies_only_when_the_buffer_is_longer() {
    let mut buffer = [0u8; 4];
    assert_eq!(strxfrm(Some(&mut buffer), b"abc"), 3);
    assert_eq!(&buffer[..3], b"abc");
    let mut small = [0xaa; 2];
    assert_eq!(strxfrm(Some(&mut small), b"abc"), 3);
    assert_eq!(small, [0xaa; 2]);
    assert_eq!(strxfrm(None, b"abc"), 3);
}

#[test]
fn wcscoll_and_wcsxfrm_use_unsigned_code_units() {
    assert_eq!(wcscoll(&[1, 2], &[1, 2]), 0);
    assert!(wcscoll(&[0x8000_0000], &[1]) > 0);
    let mut buffer = [0u32; 4];
    assert_eq!(wcsxfrm(Some(&mut buffer), &[1, 2, 3]), 3);
    assert_eq!(buffer, [1, 2, 3, 0]);
    let mut small = [9u32; 3];
    assert_eq!(wcsxfrm(Some(&mut small), &[1, 2, 3]), 3);
    assert_eq!(small, [1, 2, 0]);
}

const ORDER: &[u8] = b"aAbBcCdDeEfFgGhHiIjJkKlLmMnNoOpPqQrRsStTuUvVwWxXyYzZ";

#[test]
fn a_table_orders_case_insensitively_with_lower_first() {
    let table = Collation::from_order(ORDER).expect("order table");
    assert!(table.compare(b"a", b"B") < 0);
    assert!(table.compare(b"abc", b"ABD") < 0);
    assert!(table.compare(b"abc", b"abc") == 0);
    assert!(table.compare(b"ab", b"aB") < 0);
    assert!(table.compare(b"aB", b"Aa") > 0);
}

#[test]
fn a_table_rejects_a_truncated_order() {
    assert!(Collation::from_order(b"aAbB").is_none());
    let mut duplicate = ORDER.to_vec();
    duplicate[0] = b'b';
    assert!(Collation::from_order(&duplicate).is_none());
}

#[test]
fn strxfrm_keys_preserve_the_table_order() {
    let table = Collation::from_order(ORDER).expect("order table");
    let pairs: [(&[u8], &[u8]); 6] = [
        (b"a", b"B"),
        (b"abc", b"ABD"),
        (b"abc", b"abc"),
        (b"ab", b"aB"),
        (b"aB", b"Aa"),
        (b"", b"a"),
    ];
    for (left, right) in pairs {
        let mut left_key = alloc::vec![0u8; table.xfrm_len(left)];
        let mut right_key = alloc::vec![0u8; table.xfrm_len(right)];
        table.xfrm(&mut left_key, left);
        table.xfrm(&mut right_key, right);
        assert!(
            !left_key.contains(&0) && !right_key.contains(&0),
            "a strxfrm key must not contain NUL before its terminator"
        );
        let expected = table.compare(left, right);
        let actual = match left_key.cmp(&right_key) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Equal => 0,
            core::cmp::Ordering::Greater => 1,
        };
        assert_eq!(
            actual, expected,
            "strxfrm key order disagreed for {:?} and {:?}",
            left, right
        );
    }
}
