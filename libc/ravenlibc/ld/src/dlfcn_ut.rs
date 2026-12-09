// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

#[test]
fn a_reserved_descriptor_is_owned_until_it_is_released() {
    let ledger = TlsDescLedger::new();
    let first = ledger.reserve(ObjId(41)).expect("first descriptor");
    let second = ledger.reserve(ObjId(42)).expect("second descriptor");
    assert_ne!(first, second);
    assert_eq!(ledger.owners[first].load(Ordering::Acquire), ObjId(41).0);
    assert_eq!(ledger.owners[second].load(Ordering::Acquire), ObjId(42).0);
    ledger.release(ObjId(41));
    assert_eq!(
        ledger.owners[first].load(Ordering::Acquire),
        NO_TLS_DESC_OWNER
    );
    assert_eq!(ledger.owners[second].load(Ordering::Acquire), ObjId(42).0);
}

#[test]
fn a_failed_load_releases_only_the_descriptors_of_the_new_objects() {
    let ledger = TlsDescLedger::new();
    let kept = ledger.reserve(ObjId(10)).expect("kept descriptor");
    let failed = ledger.reserve(ObjId(11)).expect("failed descriptor");
    ledger.release_not_in(1u64 << 10);
    assert_eq!(ledger.owners[kept].load(Ordering::Acquire), ObjId(10).0);
    assert_eq!(
        ledger.owners[failed].load(Ordering::Acquire),
        NO_TLS_DESC_OWNER
    );
}

#[test]
fn the_descriptor_budget_is_bounded_and_reusable() {
    let ledger = TlsDescLedger::new();
    let mut slots = Vec::new();
    for index in 0..MAX_TLS_DESCRIPTORS {
        slots.push(
            ledger
                .reserve(ObjId(200 + index as u32))
                .expect("budget slot"),
        );
    }
    assert_eq!(slots.len(), 64);
    assert_eq!(ledger.reserve(ObjId(999)), None);
    ledger.release(ObjId(200));
    assert!(ledger.reserve(ObjId(999)).is_some());
}
