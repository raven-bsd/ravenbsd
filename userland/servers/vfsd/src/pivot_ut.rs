// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the root pivot.

use super::*;

fn table() -> MountTable {
    let mut table = MountTable::new();
    table.mount_defaults().unwrap();
    table.mount("/root", "ufs:").unwrap();
    table
}

#[test]
fn pivot_replaces_the_root_and_keeps_every_other_mount() {
    let before = table();
    let after = pivot_root(&before, "ufs:").unwrap();
    assert_eq!(
        after
            .mounts()
            .find(|mount| mount.path == "/")
            .map(|mount| mount.scheme.as_str()),
        Some("ufs:")
    );
    for path in ["/tmp", "/dev/null", "/dev/zero", "/dev/random", "/root"] {
        assert!(
            after.mounts().any(|mount| mount.path == path),
            "{path} survived"
        );
    }
    assert_eq!(after.mounts().count(), before.mounts().count());
}

#[test]
fn pivoting_to_the_current_root_is_allowed() {
    let before = table();
    let after = pivot_root(&before, "initfs:").unwrap();
    assert_eq!(
        after
            .mounts()
            .find(|mount| mount.path == "/")
            .map(|mount| mount.scheme.as_str()),
        Some("initfs:")
    );
}

#[test]
fn an_invalid_scheme_is_rejected_without_a_table() {
    let before = table();
    assert!(pivot_root(&before, "ufs").is_err());
}

#[test]
fn pivot_preserves_non_root_mount_ids_and_allocates_a_new_root() {
    let before = table();
    let before_ids: Vec<(String, u32)> = before
        .mounts()
        .filter(|mount| mount.path != "/")
        .map(|mount| (mount.path.clone(), mount.id))
        .collect();
    let old_root = before
        .mounts()
        .find(|mount| mount.path == "/")
        .map(|mount| mount.id)
        .expect("root");
    let after = pivot_root(&before, "ufs:").expect("pivot");
    for (path, id) in &before_ids {
        assert_eq!(
            after.get(*id).map(|mount| mount.path.as_str()),
            Some(path.as_str()),
            "{path} kept its mount id"
        );
    }
    let new_root = after
        .mounts()
        .find(|mount| mount.path == "/")
        .map(|mount| mount.id)
        .expect("root");
    assert_ne!(new_root, old_root, "the root receives a fresh mount id");
    assert_eq!(
        before.get(old_root).map(|mount| mount.scheme.as_str()),
        Some("initfs:")
    );
}
