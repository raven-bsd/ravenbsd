// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! KM01-AR-07 host regression for fallible VMA removal reservation.

use super::*;

const LOW: u64 = 0x1000;
const HIGH: u64 = 0x1000_0000;

#[test]
fn remove_reservation_failure_leaves_the_tree_unchanged() {
    let mut tree = Vmas::new(LOW..HIGH);
    let start = LOW + PAGE_SIZE;
    tree.insert_with_max(start, 6 * PAGE_SIZE, 0b011, 0b111, Backing::Anonymous)
        .expect("initial area");
    arm_remove_reservation_failure();
    assert_eq!(
        tree.remove(LOW + 3 * PAGE_SIZE, 2 * PAGE_SIZE),
        Err(VmaError::OutOfMemory),
        "failed reservation must be reported before the splice mutates the tree"
    );
    disarm_remove_reservation_failure();
    assert_eq!(tree.len(), 1);
    let unchanged = tree.find(LOW + 3 * PAGE_SIZE).expect("area intact");
    assert_eq!(unchanged.start(), start);
    assert_eq!(unchanged.len(), 6 * PAGE_SIZE);

    assert_eq!(tree.remove(LOW + 3 * PAGE_SIZE, 2 * PAGE_SIZE), Ok(1));
    assert_eq!(tree.len(), 2);
    assert!(tree.find(LOW + 3 * PAGE_SIZE).is_none());
}
