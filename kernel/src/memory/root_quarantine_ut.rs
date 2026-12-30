// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host regressions for active-root destruction ordering and containment retention.

use super::*;

const ROOT_A: u64 = 0x0000_0000_0100_0000;
const ROOT_B: u64 = 0x0000_0000_0200_0000;

#[test]
fn retirement_marker_does_not_claim_inactive_until_current_root_departs() {
    let lifecycle = RootLifecycle::new();
    let a = lifecycle.register_root(ROOT_A).expect("register A");
    let b = lifecycle.register_root(ROOT_B).expect("register B");
    assert!(lifecycle.initialize_current(0, ROOT_A, a));
    let retirement = lifecycle
        .begin_retirement(ROOT_A, a)
        .expect("retirement marker");
    assert!(lifecycle.is_retiring(a));
    assert!(lifecycle.root_referenced(a));
    assert!(!retirement.root_inactive());
    let activation = lifecycle
        .begin_activation(0, ROOT_B, b)
        .expect("switch away from retiring current root");
    lifecycle.complete_activation(activation);
    assert!(retirement.root_inactive());
    lifecycle.finish_retirement(retirement);
    assert!(!lifecycle.validate_binding(ROOT_A, a));
}

#[test]
fn destruction_proves_root_inactive_before_releasing_mapped_ownership() {
    let uspace = include_str!("uspace.rs");
    let table_retire = include_str!("table_retire.rs");
    let reclaim_start = uspace
        .find("fn reclaim_with_retirement(")
        .expect("production reclaim entry");
    let reclaim = &uspace[reclaim_start..];
    let check = reclaim
        .find("retirement_root_unreferenced")
        .expect("reclaim must prove the retiring root is unreferenced before data release");
    let free = reclaim
        .find("self.free_user_frames()")
        .expect("production data release");
    assert!(
        check < free,
        "root quiescence must be checked before mapped payload release"
    );
    assert!(
        reclaim.contains("quarantine_address_space_root"),
        "active roots must retain their whole table tree and payload"
    );
    let park_start = uspace
        .find("fn park_quarantine(")
        .expect("reserved containment transfer helper");
    let park = &uspace[park_start..];
    let reserve = park
        .find("table.try_reserve(1)")
        .expect("containment storage reservation");
    let take = park
        .find("self.take_owner_for_quarantine()")
        .expect("complete owner transfer");
    assert!(
        reserve < take,
        "containment must reserve storage before moving any owned field"
    );
    assert!(uspace.contains("retryable: bool"));
    assert!(uspace.contains("!table.get(index).is_some_and(|entry| entry.retryable)"));
    assert!(table_retire.contains("pub(crate) fn retirement_root_unreferenced("));
    assert!(table_retire.contains("pub(crate) fn quarantine_address_space_root("));
}
