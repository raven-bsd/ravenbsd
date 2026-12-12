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
    key_len_inc(ino, incarnation, offset, 4096)
}

fn key_len_inc(ino: u64, incarnation: u64, offset: u64, len: u64) -> PagerKey {
    PagerKey {
        file: FileKey::new(
            ProviderId::new(1).expect("nonzero provider"),
            ino,
            incarnation,
        )
        .expect("nonzero incarnation"),
        offset,
        len,
    }
}

fn insert(pagers: &mut PagerTable, object: u32, target: u32, key: PagerKey) -> LeaseToken {
    pagers.insert(key, object, target, false, true)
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
    insert(&mut pagers, 7, 100, shared);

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
    insert(&mut pagers, 7, 100, shared);
    insert(&mut pagers, 8, 101, key(43, 0));

    assert_eq!(
        pagers.join(&shared),
        Some(7),
        "a second shared view of one file range resolves to the first pager object"
    );
    assert_eq!(
        pagers.join(&key(42, 4096)),
        Some(7),
        "a different window of the same live file resolves to the same file backing"
    );
}

#[test]
fn overlapping_windows_share_one_object_and_each_grant_is_admitted() {
    let mut pagers = PagerTable::new();
    let whole = key_len_inc(42, 1, 0, 8192);
    insert(&mut pagers, 7, 100, whole);

    assert_eq!(pagers.join(&key(42, 4096)), Some(7));
    assert_eq!(pagers.join(&key_len_inc(42, 1, 0, 4096)), Some(7));
    assert_eq!(pagers.join(&key_len_inc(42, 1, 0, 4096)), Some(7));
    assert_eq!(
        pagers.shared.get(&key(42, 8192).file),
        Some(&7),
        "identity ignores the window"
    );

    let region = pagers.get(7).expect("one file backing");
    assert!(
        region.admits(0, 8192),
        "the whole-file grant covers the object"
    );
    assert!(
        region.admits(4096, 4096),
        "the one-page overlap is an admitted window"
    );
    assert!(
        !region.admits(8192, 4096),
        "a fault outside every granted window is not admitted"
    );
    assert_eq!(
        region.windows.len(),
        3,
        "exact duplicate windows are not repeated"
    );
}

#[test]
fn a_new_incarnation_of_the_same_inode_is_a_new_backing() {
    let mut pagers = PagerTable::new();
    let old = key_inc(42, 1, 0);
    let reused = key_inc(42, 2, 0);
    insert(&mut pagers, 7, 100, old);

    assert_eq!(pagers.join(&old), Some(7));
    assert_eq!(
        pagers.join(&reused),
        None,
        "an inode reused after the old LiveNode retired is a different backing"
    );
}

#[test]
fn the_same_inode_on_two_provider_instances_is_two_backings() {
    let mut pagers = PagerTable::new();
    let first = PagerKey {
        file: FileKey::new(ProviderId::new(1).expect("provider"), 42, 1).expect("file"),
        offset: 0,
        len: 4096,
    };
    let second = PagerKey {
        file: FileKey::new(ProviderId::new(2).expect("provider"), 42, 1).expect("file"),
        offset: 0,
        len: 4096,
    };
    insert(&mut pagers, 7, 100, first);
    insert(&mut pagers, 8, 101, second);

    assert_eq!(pagers.join(&first), Some(7));
    assert_eq!(
        pagers.join(&second),
        Some(8),
        "equal inode and window on another provider instance must not alias"
    );
}

#[test]
fn a_source_close_does_not_retire_the_pager() {
    let mut pagers = PagerTable::new();
    let shared = key(42, 0);
    insert(&mut pagers, 7, 100, shared);

    let retired = pagers.source_closed(3, 100);
    assert!(
        retired.is_empty(),
        "the mapping owns the backing reference, so close(2) retires no pager"
    );
    assert_eq!(pagers.get(7).expect("region").file, shared.file);
    assert_eq!(pagers.get(8), None);
}

#[test]
fn release_lease_retires_only_the_matching_lease() {
    let mut pagers = PagerTable::new();
    let first = insert(&mut pagers, 9, 103, key(43, 0));
    let second = insert(&mut pagers, 10, 104, key(44, 0));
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
    let assigned = insert(&mut pagers, 9, 103, first);
    let other = insert(&mut pagers, 10, 104, key(44, 0));
    assert_ne!(assigned.get(), 0);
    assert_ne!(assigned, other);
    let (region, released) = pagers.release(9).expect("region");
    assert_eq!(region.object, 9);
    assert_eq!(released, assigned);
    assert_eq!(pagers.get(9), None);
    assert_eq!(pagers.join(&first), None);
    assert_eq!(pagers.release(9), None);
    assert!(pagers.get(10).is_some(), "the other lease survives");
}

#[test]
fn truncating_the_backing_object_retires_only_that_identity() {
    let mut pagers = PagerTable::new();
    let first = key(42, 0);
    insert(&mut pagers, 7, 100, first);
    insert(&mut pagers, 8, 101, key(42, 4096));
    insert(&mut pagers, 9, 102, key(43, 0));

    let retired = pagers.retire_file(&first.file);
    let objects: Vec<u32> = retired.iter().map(|(region, _)| region.object).collect();
    assert_eq!(objects, vec![7, 8]);
    assert_eq!(pagers.get(7), None);
    assert_eq!(pagers.get(8), None);
    assert_eq!(pagers.join(&first), None);
    assert_eq!(
        pagers.get(9).expect("region").file,
        key(43, 0).file,
        "an unrelated backing object keeps its pager"
    );
}

#[test]
fn truncating_one_incarnation_keeps_a_reused_inode_backing() {
    let mut pagers = PagerTable::new();
    let old = key_inc(42, 1, 0);
    let reused = key_inc(42, 2, 0);
    insert(&mut pagers, 7, 100, old);
    insert(&mut pagers, 8, 101, reused);

    let retired = pagers.retire_file(&old.file);
    assert_eq!(retired.len(), 1);
    assert_eq!(pagers.get(7), None);
    assert_eq!(
        pagers.join(&reused),
        Some(8),
        "a shrink of the retired incarnation must not retire the reused inode"
    );
}

#[test]
fn a_stale_lease_never_retires_a_live_region() {
    let mut pagers = PagerTable::new();
    let key = key(42, 0);
    let live = insert(&mut pagers, 7, 100, key);
    let stale = LeaseToken::new(live.get().saturating_add(100)).expect("nonzero stale lease");

    assert_eq!(
        pagers.release_lease(stale),
        None,
        "an unknown token must not match a live lease"
    );
    assert_eq!(pagers.live(), 1, "the live region is unchanged");
    assert_eq!(
        pagers.get(7).expect("region").file,
        key.file,
        "stale provenance must not mutate the backing"
    );
    let (region, released) = pagers.release_lease(live).expect("live lease");
    assert_eq!(region.object, 7);
    assert_eq!(released, live);
    assert_eq!(pagers.live(), 0);
}
