// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for byte-path mount routing.

use super::*;

#[test]
fn managed_map_and_fd_status_calls_reach_the_ofd_lane_not_the_legacy_decoder() {
    let request = raven_proto_fs::FileMapRequest::new(0, 4096, false, raven_proto_fs::PROT_READ);
    let mut bytes = [0u8; raven_proto_fs::FILE_MAP_LEN];
    request.encode(&mut bytes).unwrap();
    assert_eq!(is_control_call(&bytes), Ok(false));
    for op in [26u16, 27] {
        let mut bytes = [0u8; raven_proto_fs::CALL_HEADER_LEN];
        bytes[..2].copy_from_slice(&raven_proto_fs::VERSION.to_le_bytes());
        bytes[2..4].copy_from_slice(&op.to_le_bytes());
        assert_eq!(is_control_call(&bytes), Ok(false));
    }
}

#[test]
fn namespace_controls_and_malformed_requests_keep_their_own_routing() {
    for call in [Call::Sync, Call::Umount { path: b"/tmp/m" }] {
        let mut bytes = [0u8; 64];
        let len = CallRequest::new(call).encode(&mut bytes).unwrap();
        assert_eq!(is_control_call(&bytes[..len]), Ok(true));
    }
    assert_eq!(is_control_call(b"bad"), Err(Errno::EPROTO));
}

fn table() -> MountTable {
    let mut table = MountTable::new();
    table.mount("/", "initfs:").unwrap();
    table.mount("/tmp", "ramfs:").unwrap();
    table.mount("/tmp/nested", "nested:").unwrap();
    table
}

#[test]
fn root_mount_strips_the_leading_slash() {
    let table = table();
    assert_eq!(
        mount_suffix(&table, b"/usr/bin"),
        Ok((1, b"usr/bin".to_vec()))
    );
}

#[test]
fn mount_point_has_an_empty_suffix() {
    let table = table();
    assert_eq!(mount_suffix(&table, b"/tmp"), Ok((2, Vec::new())));
    assert_eq!(mount_suffix(&table, b"/"), Ok((1, Vec::new())));
}

#[test]
fn the_longest_mount_prefix_wins() {
    let table = table();
    assert_eq!(
        mount_suffix(&table, b"/tmp/nested/file"),
        Ok((3, b"file".to_vec()))
    );
    assert_eq!(
        mount_suffix(&table, b"/tmp/file"),
        Ok((2, b"file".to_vec()))
    );
}

#[test]
fn a_component_prefix_of_a_mount_name_is_not_a_mount() {
    let table = table();
    assert_eq!(mount_suffix(&table, b"/tmpx"), Ok((1, b"tmpx".to_vec())));
}

#[test]
fn non_utf8_suffix_bytes_are_preserved() {
    let table = table();
    assert_eq!(
        mount_suffix(&table, b"/tmp/\xff\xfe"),
        Ok((2, b"\xff\xfe".to_vec()))
    );
}

#[test]
fn parent_bytes_drops_the_final_component() {
    assert_eq!(parent_bytes(b"a/b/c"), b"a/b");
    assert_eq!(parent_bytes(b"a"), b"");
    assert_eq!(parent_bytes(b""), b"");
    assert_eq!(parent_bytes(b"a/b/"), b"a");
}

#[test]
fn component_prefixes_walk_from_the_top() {
    let prefixes = component_prefixes(b"a/b/c");
    assert_eq!(prefixes, vec![&b"a"[..], &b"a/b"[..], &b"a/b/c"[..]]);
    assert_eq!(component_prefixes(b""), Vec::<&[u8]>::new());
    assert_eq!(component_prefixes(b"/"), Vec::<&[u8]>::new());
    assert_eq!(component_prefixes(b"a/"), vec![&b"a"[..]]);
}

#[test]
fn relative_to_root_strips_the_open_prefix() {
    assert_eq!(relative_to_root("/", "/a/b"), Ok("/a/b"));
    assert_eq!(relative_to_root("/chroot", "/chroot"), Ok(""));
    assert_eq!(relative_to_root("/chroot", "/chroot/etc"), Ok("/etc"));
    assert_eq!(relative_to_root("/chroot", "/chrootx"), Err(Errno::ENOENT));
    assert_eq!(relative_to_root("/chroot", "/etc"), Err(Errno::ENOENT));
}

#[test]
fn component_prefixes_keep_non_utf8_bytes() {
    assert_eq!(
        component_prefixes(b"\xff/b"),
        vec![&b"\xff"[..], &b"\xff/b"[..]]
    );
}

#[test]
fn fifo_stat_is_detected() {
    let mut stat = Stat {
        mode: S_IFIFO | 0o600,
        ..Stat::default()
    };
    assert!(is_fifo(stat));
    stat.mode = raven_proto_fs::S_IFREG | 0o600;
    assert!(!is_fifo(stat));
}
