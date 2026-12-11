// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the aggregate root-snapshot budget.

use super::*;

#[test]
fn the_budget_admits_up_to_eight_mib_and_rejects_the_next_byte() {
    let mut budget = SnapshotBudget::new();
    assert_eq!(budget.try_reserve(SNAPSHOT_BUDGET), Ok(()));
    assert_eq!(budget.used(), SNAPSHOT_BUDGET);
    assert_eq!(budget.try_reserve(1), Err(Errno::E2BIG));
    assert_eq!(budget.used(), SNAPSHOT_BUDGET);
}

#[test]
fn a_failed_reservation_does_not_consume_room() {
    let mut budget = SnapshotBudget::new();
    assert_eq!(budget.try_reserve(SNAPSHOT_BUDGET - 4), Ok(()));
    assert_eq!(budget.try_reserve(8), Err(Errno::E2BIG));
    assert_eq!(budget.used(), SNAPSHOT_BUDGET - 4);
    budget.release(SNAPSHOT_BUDGET - 4);
    assert_eq!(budget.used(), 0);
}
