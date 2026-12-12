// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the aggregate merged-directory snapshot budget.

use super::*;

#[test]
fn snapshot_budget_accepts_the_exact_limit() {
    let mut budget = SnapshotBudget::new();
    budget.try_reserve(SNAPSHOT_BUDGET).expect("exact limit");
    assert_eq!(budget.used(), SNAPSHOT_BUDGET);
    budget.release(SNAPSHOT_BUDGET);
    assert_eq!(budget.used(), 0);
}

#[test]
fn snapshot_budget_rejects_without_a_partial_reservation() {
    let mut budget = SnapshotBudget::new();
    budget.try_reserve(SNAPSHOT_BUDGET).expect("exact limit");
    assert_eq!(budget.try_reserve(1), Err(Errno::E2BIG));
    assert_eq!(budget.used(), SNAPSHOT_BUDGET);
}

#[test]
fn snapshot_budget_release_never_underflows() {
    let mut budget = SnapshotBudget::new();
    budget.release(4096);
    assert_eq!(budget.used(), 0);
}

#[test]
fn snapshot_budget_overflow_is_enomem() {
    let mut budget = SnapshotBudget::new();
    budget.try_reserve(SNAPSHOT_BUDGET).expect("exact limit");
    assert_eq!(budget.try_reserve(usize::MAX), Err(Errno::ENOMEM));
    assert_eq!(budget.used(), SNAPSHOT_BUDGET);
}
