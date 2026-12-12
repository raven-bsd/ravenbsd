// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Unit tests for the mount table.

use super::*;

fn table() -> MountTable {
    let mut table = MountTable::new();
    table.mount("/", "initfs:").expect("root");
    table
}

fn mount_id(table: &MountTable, path: &str) -> MountId {
    table.resolve(path).expect("resolve").0
}

#[test]
fn root_resolves_whole_tree() {
    let table = table();
    let root = mount_id(&table, "/");
    assert_eq!(table.resolve("/").expect("root"), (root, ""));
    assert_eq!(
        table.resolve("/etc/mounts").expect("file"),
        (root, "etc/mounts")
    );
    assert_eq!(table.resolve("/a/b/c").expect("deep"), (root, "a/b/c"));
}

#[test]
fn longest_prefix_wins() {
    let mut table = table();
    let tmp = table.mount("/tmp", "ramfs:").expect("tmp");
    let nested = table.mount("/tmp/x", "zero:").expect("nested");
    assert_eq!(table.resolve("/tmp/a").expect("tmp file"), (tmp, "a"));
    assert_eq!(table.resolve("/tmp").expect("tmp root"), (tmp, ""));
    assert_eq!(table.resolve("/tmp/x").expect("nested root"), (nested, ""));
    assert_eq!(
        table.resolve("/tmp/x/a").expect("nested file"),
        (nested, "a")
    );
    let root = mount_id(&table, "/");
    assert_eq!(table.resolve("/tmpx").expect("not tmp"), (root, "tmpx"));
}

#[test]
fn exact_mount_point_maps_to_empty_suffix() {
    let mut table = table();
    let tmp = table.mount("/tmp", "ramfs:").expect("tmp");
    assert_eq!(table.resolve("/tmp").expect("tmp"), (tmp, ""));
}

#[test]
fn missing_mount_is_enoent() {
    let table = MountTable::new();
    assert_eq!(table.resolve("/x"), Err(Errno::ENOENT));
}

#[test]
fn relative_or_empty_path_is_invalid() {
    let table = table();
    assert_eq!(table.resolve("a"), Err(Errno::EINVAL));
    assert_eq!(table.resolve(""), Err(Errno::EINVAL));
}

#[test]
fn non_normalized_mount_points_are_rejected() {
    let mut table = MountTable::new();
    assert_eq!(table.mount("tmp", "ramfs:"), Err(Errno::EINVAL));
    assert_eq!(table.mount("/a//b", "ramfs:"), Err(Errno::EINVAL));
    assert_eq!(table.mount("/a/", "ramfs:"), Err(Errno::EINVAL));
    assert_eq!(table.mount("/a/../b", "ramfs:"), Err(Errno::EINVAL));
}

#[test]
fn invalid_schemes_are_rejected() {
    let mut table = MountTable::new();
    for scheme in ["", "ramfs", ":ramfs", "a/b:", "a:b:", "x\0:"] {
        assert_eq!(table.mount("/", scheme), Err(Errno::EINVAL), "{scheme:?}");
    }
}

#[test]
fn duplicate_mount_is_eexist() {
    let mut table = table();
    assert_eq!(table.mount("/", "ramfs:"), Err(Errno::EEXIST));
}

#[test]
fn maximum_mounts_are_enforced() {
    let mut table = MountTable::new();
    for index in 0..MAX_MOUNTS {
        let path = alloc::format!("/m{index}");
        table.mount(&path, "ramfs:").expect("mount");
    }
    assert_eq!(table.len(), MAX_MOUNTS);
    assert_eq!(table.mount("/extra", "ramfs:"), Err(Errno::ENOSPC));
}

#[test]
fn mount_ids_are_stable_and_not_reused() {
    let mut table = table();
    let first = table.mount("/tmp", "ramfs:").expect("tmp");
    let second = table.mount("/var", "ramfs:").expect("var");
    table.umount("/tmp").expect("umount");
    let third = table.mount("/tmp", "ramfs:").expect("remount");
    assert!(first < second && second < third);
    assert_eq!(table.get(first), None);
    assert_eq!(table.get(second).expect("var").path, "/var");
    assert_eq!(table.get(third).expect("tmp").path, "/tmp");
}

#[test]
fn umount_missing_is_enoent() {
    let mut table = table();
    assert_eq!(table.umount("/tmp"), Err(Errno::ENOENT));
}

#[test]
fn umount_root_with_others_is_ebusy() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    assert_eq!(table.umount("/"), Err(Errno::EBUSY));
}

#[test]
fn umount_root_alone_is_allowed() {
    let mut table = table();
    table.umount("/").expect("root");
    assert!(table.is_empty());
}

#[test]
fn umount_with_a_lease_is_ebusy() {
    let mut table = table();
    let tmp = table.mount("/tmp", "ramfs:").expect("tmp");
    let lease = table.acquire_lease(tmp).expect("lease");
    assert_eq!(table.umount("/tmp"), Err(Errno::EBUSY));
    table.release_lease(lease).expect("release");
    table.umount("/tmp").expect("tmp");
}

#[test]
fn umount_requires_normalized_path() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    assert_eq!(table.umount("tmp"), Err(Errno::EINVAL));
    assert_eq!(table.umount("/tmp/"), Err(Errno::EINVAL));
}

#[test]
fn rename_same_mount_is_ok() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    assert_eq!(table.rename("/tmp/a", "/tmp/b"), Ok(()));
}

#[test]
fn rename_across_mounts_is_exdev() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    assert_eq!(table.rename("/tmp/a", "/etc/a"), Err(Errno::EXDEV));
}

#[test]
fn rename_missing_path_is_enoent() {
    let table = MountTable::new();
    assert_eq!(table.rename("/nope", "/also"), Err(Errno::ENOENT));
}

#[test]
fn mounts_below_root_lists_only_direct_children() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    table.mount("/dev/null", "null:").expect("null");
    table.mount("/tmp/x", "zero:").expect("nested");
    let children: Vec<&str> = table
        .mounts_below("/")
        .iter()
        .map(|mount| mount.path.as_str())
        .collect();
    assert_eq!(children, ["/tmp"]);
}

#[test]
fn mounts_below_nested_lists_direct_children() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    table.mount("/tmp/x", "zero:").expect("x");
    table.mount("/tmp/x/y", "rand:").expect("y");
    let children: Vec<&str> = table
        .mounts_below("/tmp")
        .iter()
        .map(|mount| mount.path.as_str())
        .collect();
    assert_eq!(children, ["/tmp/x"]);
}

#[test]
fn mounts_below_missing_path_is_empty() {
    let table = table();
    assert!(table.mounts_below("/none").is_empty());
}

#[test]
fn defaults_are_mounted() {
    let mut table = MountTable::new();
    assert_eq!(table.mount_defaults(), Ok(DEFAULT_MOUNTS.len()));
    assert_eq!(table.len(), DEFAULT_MOUNTS.len());
    assert_eq!(
        table
            .get(table.resolve("/tmp/a").expect("tmp").0)
            .expect("tmp")
            .path,
        "/tmp"
    );
    assert_eq!(
        table
            .get(table.resolve("/dev/null").expect("null").0)
            .expect("null")
            .path,
        "/dev/null"
    );
}

#[test]
fn parse_mounts_accepts_comments_and_blank_lines() {
    let parsed = parse_mounts("# table\n\n/ initfs:\n/tmp ramfs: # trailing\n/dev/null null:\n")
        .expect("parse");
    assert_eq!(
        parsed,
        vec![
            ("/".to_string(), "initfs:".to_string()),
            ("/tmp".to_string(), "ramfs:".to_string()),
            ("/dev/null".to_string(), "null:".to_string()),
        ]
    );
}

#[test]
fn parse_mounts_rejects_bad_lines() {
    assert_eq!(parse_mounts("/\n"), Err(Errno::EINVAL));
    assert_eq!(parse_mounts("/ initfs: extra\n"), Err(Errno::EINVAL));
    assert_eq!(parse_mounts("tmp ramfs:\n"), Err(Errno::EINVAL));
    assert_eq!(parse_mounts("/ ramfs\n"), Err(Errno::EINVAL));
}

#[test]
fn parse_mounts_rejects_duplicate_paths() {
    assert_eq!(parse_mounts("/ initfs:\n/ ramfs:\n"), Err(Errno::EEXIST));
}

#[test]
fn parse_mounts_normalizes_nothing() {
    assert_eq!(parse_mounts("// initfs:\n"), Err(Errno::EINVAL));
}

#[test]
fn normalized_rejects_relative_and_normalizes_dots() {
    assert_eq!(normalized("a"), Err(Errno::EINVAL));
    assert_eq!(normalized("/a/./b/..").expect("normalized"), "/a");
}

#[test]
fn valid_scheme_requires_trailing_colon() {
    assert!(valid_scheme("ramfs:"));
    assert!(valid_scheme("a-b_c:"));
    for scheme in ["", ":", "ramfs", "a/b:", "a:b:"] {
        assert!(!valid_scheme(scheme), "{scheme:?}");
    }
}

#[test]
fn root_only_table_resolves_root() {
    let table = table();
    let root = mount_id(&table, "/");
    assert_eq!(table.resolve("/").expect("root"), (root, ""));
    assert_eq!(table.resolve("/x").expect("x"), (root, "x"));
}

#[test]
fn nested_mount_keeps_its_parent_busy() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    let nested = table.mount("/tmp/x", "zero:").expect("nested");
    assert_eq!(table.umount("/tmp"), Err(Errno::EBUSY));
    assert_eq!(table.resolve("/tmp/x/a").expect("nested"), (nested, "a"));
    table.umount("/tmp/x").expect("nested");
    table.umount("/tmp").expect("tmp");
}

#[test]
fn mount_scheme_is_returned() {
    let mut table = table();
    let tmp = table.mount("/tmp", "ramfs:").expect("tmp");
    assert_eq!(table.get(tmp).expect("tmp").scheme, "ramfs:");
}

#[test]
fn mount_id_overflow_is_enfile() {
    assert_eq!(checked_next_id(MountId::MAX - 1), Ok(MountId::MAX));
    assert_eq!(checked_next_id(MountId::MAX), Err(Errno::ENFILE));
}

#[test]
fn mount_below_exact_equals_itself() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    table.mount("/tmp/x", "zero:").expect("nested");
    assert!(table.mounts_below("/tmp").iter().all(|m| m.path != "/tmp"));
}

#[test]
fn default_table_is_empty_and_allocates_a_positive_id() {
    let mut table = MountTable::default();
    assert!(table.is_empty());
    assert!(table.mount("/", "initfs:").expect("root") >= 1);
}

#[test]
fn prefix_without_a_component_boundary_does_not_match() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    let root = mount_id(&table, "/");
    assert_eq!(table.resolve("/tm").expect("root path"), (root, "tm"));
}

#[test]
fn parse_mounts_empty_text_is_empty() {
    assert_eq!(parse_mounts(""), Ok(Vec::new()));
    assert_eq!(parse_mounts("  \n# only\n"), Ok(Vec::new()));
}

#[test]
fn parse_mounts_inline_comment_is_ignored() {
    assert_eq!(
        parse_mounts("/ initfs: # root\n"),
        Ok(vec![("/".to_string(), "initfs:".to_string())])
    );
}

#[test]
fn umount_one_mount_keeps_the_others() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    table.mount("/var", "ramfs:").expect("var");
    let root = mount_id(&table, "/");
    let var = mount_id(&table, "/var");
    table.umount("/tmp").expect("tmp");
    assert_eq!(table.resolve("/var/a").expect("var").0, var);
    assert_eq!(table.resolve("/tmp/a").expect("root").0, root);
}

#[test]
fn mounts_iterator_is_in_id_order() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    table.mount("/var", "ramfs:").expect("var");
    let ids: Vec<MountId> = table.mounts().map(|mount| mount.id).collect();
    assert_eq!(ids.len(), 3);
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn rename_same_path_is_ok() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    assert_eq!(table.rename("/tmp/a", "/tmp/a"), Ok(()));
}

#[test]
fn rename_exact_mount_points_on_different_mounts_is_exdev() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    assert_eq!(table.rename("/tmp", "/"), Err(Errno::EXDEV));
}

#[test]
fn mount_defaults_twice_is_eexist() {
    let mut table = MountTable::new();
    table.mount_defaults().expect("defaults");
    assert_eq!(table.mount_defaults(), Err(Errno::EEXIST));
}

#[test]
fn shell_profile_routes_the_pty_namespace() {
    // K536 rev181: `/dev/pts/<N>` must reach the pty server as slot `N`, not fall through to the
    // root initfs mount (which has no `/dev/pts`). The real profile file is the input, so deleting
    // the `/dev/pts pty:` line makes this row red.
    const PROFILE: &str = include_str!("../../../profiles/shell.d/mounts");
    let parsed = parse_mounts(PROFILE).expect("shell.d/mounts");
    let mut table = MountTable::new();
    for (path, scheme) in &parsed {
        table.mount(path, scheme).expect("mount");
    }
    let (id, suffix) = table.resolve("/dev/pts/1").expect("pty slave");
    assert_eq!(table.get(id).expect("mount").scheme, "pty:");
    assert_eq!(suffix, "1");
    let (id, suffix) = table.resolve("/dev/pts/42").expect("pty slave");
    assert_eq!(table.get(id).expect("mount").scheme, "pty:");
    assert_eq!(suffix, "42");
    // A sibling name that shares the prefix but not a whole component stays on the root mount.
    let (id, _) = table.resolve("/dev/ptsx").expect("sibling");
    assert_eq!(table.get(id).expect("mount").scheme, "initfs:");
}

#[test]
fn same_mount_uses_the_longest_prefix() {
    let mut table = table();
    table.mount("/tmp", "ramfs:").expect("tmp");
    assert!(table.same_mount("/tmp/a", "/tmp/b").expect("tmp pair"));
    assert!(!table.same_mount("/tmp/a", "/etc").expect("root pair"));
    assert!(table.same_mount("/etc", "/etc/mounts").expect("root pair"));
    assert_eq!(table.same_mount("relative", "/"), Err(Errno::EINVAL));
}

#[test]
fn lease_pins_a_mount_until_the_last_release() {
    let mut table = table();
    let tmp = table.mount("/tmp", "ramfs:").expect("tmp");
    let first = table.acquire_lease(tmp).expect("lease");
    let second = table.acquire_lease(tmp).expect("lease");
    assert_eq!(table.lease_count(tmp), 2);
    assert_eq!(table.umount("/tmp"), Err(Errno::EBUSY));
    // A refused unmount reopens admission: the same row can take another lease.
    let third = table.acquire_lease(tmp).expect("reopened");
    table.release_lease(first).expect("release");
    table.release_lease(second).expect("release");
    assert_eq!(table.umount("/tmp"), Err(Errno::EBUSY));
    table.release_lease(third).expect("release");
    assert_eq!(table.lease_count(tmp), 0);
    table.umount("/tmp").expect("tmp");
}

#[test]
fn pivot_detaches_a_leased_root_and_keeps_every_other_id() {
    let mut table = table();
    let old_root = mount_id(&table, "/");
    let tmp = table.mount("/tmp", "ramfs:").expect("tmp");
    let lease = table.acquire_lease(old_root).expect("root lease");
    let new_root = table.replace_root("ufs:").expect("pivot");
    assert_ne!(old_root, new_root);
    assert_eq!(table.resolve("/").expect("root"), (new_root, ""));
    assert_eq!(table.resolve("/tmp/a").expect("tmp"), (tmp, "a"));
    assert_eq!(table.get(old_root).expect("detached").scheme, "initfs:");
    assert_eq!(table.lease_count(old_root), 1);
    assert_eq!(table.acquire_lease(old_root), Err(Errno::ENOENT));
    table.release_lease(lease).expect("release");
    assert_eq!(table.get(old_root), None);
}

#[test]
fn pivot_without_a_lease_removes_the_old_root_and_keeps_other_ids() {
    let mut table = table();
    let old_root = mount_id(&table, "/");
    let tmp = table.mount("/tmp", "ramfs:").expect("tmp");
    let new_root = table.replace_root("ufs:").expect("pivot");
    assert_eq!(table.get(old_root), None);
    assert_eq!(table.resolve("/tmp/a").expect("tmp"), (tmp, "a"));
    assert_eq!(table.get(new_root).expect("root").scheme, "ufs:");
}

#[test]
fn lease_unknown_mount_is_enoent() {
    let mut table = table();
    assert_eq!(table.acquire_lease(MountId::MAX), Err(Errno::ENOENT));
    assert_eq!(
        table.release_lease(MountLease { id: MountId::MAX }),
        Err(Errno::ENOENT)
    );
}

#[test]
fn lease_total_includes_a_detached_root() {
    let mut table = table();
    let old_root = mount_id(&table, "/");
    let lease = table.acquire_lease(old_root).expect("root lease");
    table.replace_root("ufs:").expect("pivot");
    assert_eq!(table.lease_total(), 1);
    table.release_lease(lease).expect("release");
    assert_eq!(table.lease_total(), 0);
}

#[test]
fn merge_listing_publishes_one_directory_entry_per_name() {
    let provider = {
        let entry = DirEntry {
            header: DirEntryHeader {
                ino: 7,
                kind: raven_proto_fs::DT_REG,
                name_len: 3,
                pad: [0; 6],
            },
            name: b"tmp",
        };
        let mut packed = alloc::vec![0u8; entry.encoded_len()];
        entry.encode(&mut packed).expect("encode");
        packed
    };
    let mounts = [MountListing {
        name: "tmp".to_string(),
        kind: DT_DIR,
    }];
    let merged = merge_dir_listing(&provider, &mounts).expect("merge");
    let entries: Vec<_> = DirEntryIter::new(&merged)
        .map(|entry| entry.expect("entry"))
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, b"tmp");
    assert_eq!(entries[0].header.ino, 7);
    assert_eq!(entries[0].header.kind, DT_DIR);
}

#[test]
fn directory_cookie_must_be_a_record_boundary() {
    let packed = {
        let entry = DirEntry {
            header: DirEntryHeader {
                ino: 1,
                kind: raven_proto_fs::DT_REG,
                name_len: 4,
                pad: [0; 6],
            },
            name: b"name",
        };
        let mut packed = alloc::vec![0u8; entry.encoded_len()];
        entry.encode(&mut packed).expect("encode");
        packed
    };
    assert!(dirent_boundary(&packed, 0));
    assert!(dirent_boundary(&packed, packed.len()));
    assert!(!dirent_boundary(&packed, 1));
    assert!(!dirent_boundary(&packed, packed.len() + 1));
}
