// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for mapping-pin acquisition, saturation and partial rollback.

use super::*;

#[test]
fn acquire_and_release_pair_exactly() {
    let pin = MappingPin::new();
    assert!(!pin.is_pinned());
    assert!(pin.try_acquire());
    assert!(pin.is_pinned());
    pin.release();
    assert!(!pin.is_pinned());
}

#[test]
fn saturation_refuses_without_changing_existing_protection() {
    let pin = MappingPin::new();
    pin.set_count_for_selftest(u32::MAX);
    assert!(!pin.try_acquire());
    assert_eq!(pin.count_for_selftest(), u32::MAX);
    assert!(pin.is_pinned());
}

#[test]
fn partial_acquisition_failure_rolls_back_only_acquired_pins() {
    let first = MappingPin::new();
    let second = MappingPin::new();
    second.set_count_for_selftest(u32::MAX);
    let pins = [&first, &second];
    assert!(!try_acquire_all(pins));
    assert!(!first.is_pinned());
    assert_eq!(second.count_for_selftest(), u32::MAX);
    assert!(second.is_pinned());
}

#[test]
fn release_all_releases_each_acquired_pin_once() {
    let first = MappingPin::new();
    let second = MappingPin::new();
    let pins = [&first, &second];
    assert!(try_acquire_all(pins));
    assert!(first.is_pinned() && second.is_pinned());
    release_all(pins);
    assert!(!first.is_pinned() && !second.is_pinned());
}
