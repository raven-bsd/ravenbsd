// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the bounded per-class object magazine.

use alloc::vec::Vec;

use super::*;

#[test]
fn magazine_is_lifo_and_bounded() {
    let mut cache = ObjectCache::new();
    assert_eq!(cache.pop(0), None);
    let mut index = 0usize;
    while index < OBJECT_ROUNDS {
        assert!(cache.push(0, index as u64));
        index = index.saturating_add(1);
    }
    assert!(!cache.push(0, 0xdead));
    assert_eq!(cache.stranded(), OBJECT_ROUNDS);
    let mut popped = Vec::new();
    while let Some(address) = cache.pop(0) {
        popped.push(address);
    }
    assert_eq!(popped.len(), OBJECT_ROUNDS);
    assert_eq!(popped.first().copied(), Some((OBJECT_ROUNDS - 1) as u64));
    assert_eq!(popped.last().copied(), Some(0));
    assert_eq!(cache.stranded(), 0);
}

#[test]
fn magazine_keeps_size_classes_separate() {
    let mut cache = ObjectCache::new();
    assert!(cache.push(0, 0x10));
    assert!(cache.push(1, 0x20));
    assert_eq!(cache.pop(1), Some(0x20));
    assert_eq!(cache.pop(1), None);
    assert_eq!(cache.pop(0), Some(0x10));
}

#[test]
fn overflow_drain_keeps_the_new_object() {
    let mut cache = ObjectCache::new();
    let mut index = 0usize;
    while index < OBJECT_ROUNDS {
        assert!(cache.push(0, index as u64));
        index = index.saturating_add(1);
    }
    // A full magazine rejects the push; the allocator then drains the class and retries.
    assert!(!cache.push(0, 0x100));
    while cache.pop(0).is_some() {}
    assert!(cache.push(0, 0x100));
    assert_eq!(cache.stranded(), 1);
    assert_eq!(cache.pop(0), Some(0x100));
}
