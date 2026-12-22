// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for byte-path mount routing.

use super::*;

#[test]
fn rejected_final_binding_closes_only_the_unpublished_attachment() {
    let mut closes = 0;
    let result: Result<(), Errno> = finish_attachment(|| Err(Errno::EPERM), || closes += 1);
    assert_eq!(result, Err(Errno::EPERM));
    assert_eq!(closes, 1);
    assert_eq!(finish_attachment(|| Ok(7), || closes += 1), Ok(7));
    assert_eq!(closes, 1);
}

#[test]
fn legacy_root_binds_every_request_but_probes_only_once_per_mount() {
    let mut binds = 0;
    let mut probes = 0;
    let mut unsupported = false;
    for _ in 0..10 {
        let result = probe_root(
            unsupported,
            || {
                binds += 1;
                Ok(())
            },
            || {
                probes += 1;
                Err(Errno::ENOSYS)
            },
        )
        .unwrap();
        unsupported = result.is_none();
    }
    assert_eq!((binds, probes), (10, 1));
    assert_eq!(
        probe_root(true, || Err(Errno::EPERM), || panic!()),
        Err(Errno::EPERM)
    );
    assert_eq!(
        probe_root(false, || Ok(()), || Err(Errno::EIO)),
        Err(Errno::EIO)
    );
    assert_eq!(probe_root(false, || Ok(()), || Ok(0)), Ok(Some(0)));
    assert_eq!(probe_root(false, || Ok(()), || Ok(42)), Ok(Some(42)));
}

#[test]
fn append_call_stages_both_capture_buffers_before_the_provider_syscall() {
    for (op, reply) in [(26u16, &[0u8; 4][..]), (27, &[0, 0, 0, 0, 1, 0, 0, 0][..])] {
        let mut captured_request = [0u8; raven_proto_fs::CALL_HEADER_LEN];
        captured_request[..2].copy_from_slice(&raven_proto_fs::VERSION.to_le_bytes());
        captured_request[2..4].copy_from_slice(&op.to_le_bytes());
        captured_request[4] = u8::from(op == 26);
        let mut captured_response = [0xa5; 8];
        let input_address = captured_request.as_ptr();
        let output_address = captured_response.as_ptr();
        let result = forward_raw_call(
            &captured_request,
            &mut captured_response,
            |input, output| {
                // Kernel capture::create requires a normal client VMA. Incoming server captures
                // have PTEs but no such VMA; neither captured address may be submitted again.
                if input.as_ptr() == input_address || output.as_ptr() == output_address {
                    return Err(Errno::EFAULT);
                }
                assert_eq!(input, captured_request);
                output[..reply.len()].copy_from_slice(reply);
                Ok(reply.len())
            },
        );
        assert_eq!(
            result,
            Ok(reply.len()),
            "both IPC buffers need broker-owned staging"
        );
        assert_eq!(&captured_response[..reply.len()], reply);
        assert!(
            captured_response[reply.len()..]
                .iter()
                .all(|byte| *byte == 0xa5)
        );
    }
}

#[test]
fn raw_call_preserves_provider_errors_and_checks_lengths_before_copying() {
    let request = [0u8; raven_proto_fs::CALL_HEADER_LEN];
    let mut response = [0xa5; 32];
    assert_eq!(
        forward_raw_call(&request, &mut response, |_, _| Err(Errno::ENOSYS)),
        Err(Errno::ENOSYS)
    );
    assert_eq!(response, [0xa5; 32]);
    assert_eq!(
        forward_raw_call(&request, &mut response, |_, output| Ok(output.len() + 1)),
        Err(Errno::EPROTO)
    );
    assert_eq!(response, [0xa5; 32]);
    assert_eq!(
        forward_raw_call(&request, &mut response[..3], |_, output| {
            output[..4].fill(0);
            Ok(4)
        }),
        Err(Errno::E2BIG)
    );
    assert_eq!(response, [0xa5; 32]);
    assert_eq!(
        forward_raw_call(&request[..15], &mut response, |_, _| panic!(
            "invalid header forwarded"
        )),
        Err(Errno::EPROTO)
    );
}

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

#[test]
fn nested_calls_preserve_paths_and_never_resend_after_a_provider_error() {
    let long = alloc::vec![b'a'; raven_proto_fs::MAX_PATH];
    for len in [1, 54, 55, 128, long.len()] {
        let name = &long[..len];
        let request = CallRequest::new(Call::Rename {
            from: name,
            to: name,
        });
        let mut calls = 0;
        let result = forward_typed_call(&request, |bytes| {
            calls += 1;
            assert_eq!(CallRequest::decode(bytes).unwrap(), request);
            Err::<(), _>(Errno::EIO)
        });
        assert_eq!(result, Err(Errno::EIO));
        assert_eq!(calls, 1);
    }
    let invalid = CallRequest::new(Call::Lstat { path: b"" });
    assert_eq!(forward_typed_call(&invalid, |_| Ok(())), Err(Errno::EINVAL));
}

fn table() -> (alloc::sync::Arc<MountSnapshot>, [MountId; 3]) {
    let mut table = raven_vfs_core::MountTable::new();
    let root = table.mount("/", "initfs:").unwrap();
    let tmp = table.mount("/tmp", "ramfs:").unwrap();
    let nested = table.mount("/tmp/nested", "nested:").unwrap();
    (table.snapshot(), [root, tmp, nested])
}

#[test]
fn root_mount_strips_the_leading_slash() {
    let (table, [root, _, _]) = table();
    assert_eq!(
        mount_suffix(&table, b"/usr/bin"),
        Ok((root, b"usr/bin".to_vec()))
    );
}

#[test]
fn mount_point_has_an_empty_suffix() {
    let (table, [root, tmp, _]) = table();
    assert_eq!(mount_suffix(&table, b"/tmp"), Ok((tmp, Vec::new())));
    assert_eq!(mount_suffix(&table, b"/"), Ok((root, Vec::new())));
}

#[test]
fn the_longest_mount_prefix_wins() {
    let (table, [_, tmp, nested]) = table();
    assert_eq!(
        mount_suffix(&table, b"/tmp/nested/file"),
        Ok((nested, b"file".to_vec()))
    );
    assert_eq!(
        mount_suffix(&table, b"/tmp/file"),
        Ok((tmp, b"file".to_vec()))
    );
}

#[test]
fn a_component_prefix_of_a_mount_name_is_not_a_mount() {
    let (table, [root, _, _]) = table();
    assert_eq!(mount_suffix(&table, b"/tmpx"), Ok((root, b"tmpx".to_vec())));
}

#[test]
fn non_utf8_suffix_bytes_are_preserved() {
    let (table, [_, tmp, _]) = table();
    assert_eq!(
        mount_suffix(&table, b"/tmp/\xff\xfe"),
        Ok((tmp, b"\xff\xfe".to_vec()))
    );
}

#[test]
fn independently_created_tables_route_with_their_own_issued_ids() {
    let (first, first_ids) = table();
    let (second, second_ids) = table();
    for (index, path) in [b"/".as_slice(), b"/tmp", b"/tmp/nested"]
        .into_iter()
        .enumerate()
    {
        assert_ne!(first_ids[index], second_ids[index]);
        assert_eq!(
            mount_suffix(&first, path),
            Ok((first_ids[index], Vec::new()))
        );
        assert_eq!(
            mount_suffix(&second, path),
            Ok((second_ids[index], Vec::new()))
        );
    }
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
