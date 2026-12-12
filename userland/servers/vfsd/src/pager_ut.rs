// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the vfsd file-backed pager identity.

use raven_abi::types::Rights;

use super::*;
use raven_pager::backing::{FileKey, ProviderId};

fn key(ino: u64, offset: u64) -> PagerKey {
    key_inc(ino, 1, offset)
}

fn key_inc(ino: u64, incarnation: u64, offset: u64) -> PagerKey {
    PagerKey {
        file: FileKey::new(
            ProviderId::new(1).expect("nonzero provider"),
            ino,
            incarnation,
        )
        .expect("nonzero incarnation"),
        offset,
        len: 4096,
    }
}

fn region(object: u32, target: u32, key: PagerKey) -> PagerRegion {
    PagerRegion {
        object,
        target,
        key,
        writable: false,
    }
}

#[test]
fn read_only_open_never_grants_write_on_the_mapping_object() {
    let read_only = mmap_object_rights(false);
    assert!(read_only.contains(Rights::READ));
    assert!(read_only.contains(Rights::MAP));
    assert!(
        !read_only.contains(Rights::WRITE),
        "a read-only backing open must not grant WRITE on the mapping object"
    );
    assert!(
        mmap_object_rights(true).contains(Rights::WRITE),
        "a writable backing open grants WRITE so a shared view can be admitted"
    );
}

#[test]
fn a_writable_open_upgrades_a_read_only_pager_backing() {
    let mut pagers = PagerTable::new();
    let shared = key(42, 0);
    pagers.insert(region(7, 100, shared), true);

    assert_eq!(
        pagers.upgrade_shared(7, 101),
        Some(100),
        "the read-only duplicate is released when a writable open replaces it"
    );
    let upgraded = pagers.get(7).expect("region");
    assert_eq!(upgraded.target, 101);
    assert!(upgraded.writable);
    assert_eq!(
        pagers.upgrade_shared(7, 102),
        None,
        "an already writable pager keeps its backing"
    );
    assert_eq!(pagers.get(7).expect("region").target, 101);
}

#[test]
fn one_backing_identity_shares_one_pager_object() {
    let mut pagers = PagerTable::new();
    let shared = key(42, 0);
    pagers.insert(region(7, 100, shared), true);
    pagers.insert(region(8, 101, key(43, 0)), true);

    assert_eq!(
        pagers.shared(&shared),
        Some(7),
        "a second shared view of one file range resolves to the first pager object"
    );
    assert_eq!(
        pagers.shared(&key(42, 4096)),
        Some(7),
        "a different window of the same live file resolves to the same file backing"
    );
}

#[test]
fn a_new_incarnation_of_the_same_inode_is_a_new_backing() {
    let mut pagers = PagerTable::new();
    let old = key_inc(42, 1, 0);
    let reused = key_inc(42, 2, 0);
    pagers.insert(region(7, 100, old), true);

    assert_eq!(pagers.shared(&old), Some(7));
    assert_eq!(
        pagers.shared(&reused),
        None,
        "an inode reused after the old LiveNode retired is a different backing"
    );
}

#[test]
fn a_source_close_does_not_retire_the_pager() {
    let mut pagers = PagerTable::new();
    let shared = key(42, 0);
    pagers.insert(region(7, 100, shared), true);

    let retired = pagers.source_closed(3, 100);
    assert!(
        retired.is_empty(),
        "the mapping owns the backing reference, so close(2) retires no pager"
    );
    assert_eq!(pagers.get(7), Some(region(7, 100, shared)));
    assert_eq!(pagers.get(8), None);
}

#[test]
fn release_lease_retires_only_the_matching_lease() {
    let mut pagers = PagerTable::new();
    let first = pagers.insert(region(9, 103, key(43, 0)), true);
    let second = pagers.insert(region(10, 104, key(44, 0)), true);
    let (region, released) = pagers.release_lease(second).expect("lease");
    assert_eq!(region.object, 10);
    assert_eq!(released, second);
    assert!(pagers.get(9).is_some(), "the other lease survives");
    assert!(pagers.get(10).is_none());
    assert_eq!(pagers.release_lease(second), None);
    let (region, released) = pagers.release_lease(first).expect("lease");
    assert_eq!(region.object, 9);
    assert_eq!(released, first);
}

#[test]
fn release_returns_the_exact_nonzero_lease() {
    let mut pagers = PagerTable::new();
    let first = key(43, 0);
    let assigned = pagers.insert(region(9, 103, first), true);
    let other = pagers.insert(region(10, 104, key(44, 0)), true);
    assert_ne!(assigned.get(), 0);
    assert_ne!(assigned, other);
    let (region, released) = pagers.release(9).expect("region");
    assert_eq!(region.object, 9);
    assert_eq!(released, assigned);
    assert_eq!(pagers.get(9), None);
    assert_eq!(pagers.shared(&first), None);
    assert_eq!(pagers.release(9), None);
    assert!(pagers.get(10).is_some(), "the other lease survives");
}

#[test]
fn truncating_the_backing_object_retires_only_that_identity() {
    let mut pagers = PagerTable::new();
    let first = key(42, 0);
    pagers.insert(region(7, 100, first), true);
    pagers.insert(region(8, 101, key(42, 4096)), true);
    pagers.insert(region(9, 102, key(43, 0)), true);

    let retired = pagers.retire_identity(42);
    let objects: Vec<u32> = retired.iter().map(|(region, _)| region.object).collect();
    assert_eq!(objects, vec![7, 8]);
    assert_eq!(pagers.get(7), None);
    assert_eq!(pagers.get(8), None);
    assert_eq!(pagers.shared(&first), None);
    assert_eq!(
        pagers.get(9),
        Some(region(9, 102, key(43, 0))),
        "an unrelated backing object keeps its pager"
    );
}
