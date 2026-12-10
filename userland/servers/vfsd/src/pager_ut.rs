// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the vfsd file-backed pager identity.

use raven_abi::types::Rights;

use super::*;

fn key(ino: u64, offset: u64) -> PagerKey {
    PagerKey {
        ino,
        offset,
        len: 4096,
    }
}

fn region(object: u32, target: u32, key: PagerKey) -> PagerRegion {
    PagerRegion {
        object,
        target,
        key,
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
        None,
        "a different window of the same file is not the same object"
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
fn truncating_the_backing_object_retires_only_that_identity() {
    let mut pagers = PagerTable::new();
    let first = key(42, 0);
    pagers.insert(region(7, 100, first), true);
    pagers.insert(region(8, 101, key(42, 4096)), true);
    pagers.insert(region(9, 102, key(43, 0)), true);

    let retired = pagers.retire_identity(42);
    let objects: Vec<u32> = retired.iter().map(|region| region.object).collect();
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
