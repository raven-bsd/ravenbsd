// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Platform backend tests: the netd control reply is a stream, not one record.

use super::*;
use crate::ErrnoExt;
use raven_libc_platform::backend::FakeSys;
use raven_libc_platform::fd::OfdKind;
use raven_proto_net::{IF_UP, IfName, IfaceInfo};

fn iface(name: &str, addr: [u8; 4]) -> IfaceInfo {
    IfaceInfo {
        name: IfName::new(name).expect("name"),
        addr,
        prefix: 24,
        flags: IF_UP,
        mtu: 1500,
        mac: [0x52, 0x54, 0, 0x12, 0x34, 0x56],
    }
}

fn encode(records: &[IfaceResponse]) -> Vec<u8> {
    let mut buffer = alloc::vec![0u8; 512];
    let mut at = 0usize;
    for record in records {
        let used = record.encode(&mut buffer[at..]).expect("encode");
        at = at.saturating_add(used);
    }
    buffer.truncate(at);
    buffer
}

#[test]
fn list_stream_is_split_into_its_records() {
    // netd packs `Count` then one `Iface` per interface into a single Call reply.
    let buffer = encode(&[
        IfaceResponse::Count { count: 2 },
        IfaceResponse::Iface(iface("lo", [127, 0, 0, 1])),
        IfaceResponse::Iface(iface("eth0", [10, 0, 2, 15])),
    ]);
    let records = split_responses(&buffer).expect("stream");
    assert_eq!(records.len(), 3);
    assert_eq!(records[0], IfaceResponse::Count { count: 2 });
    assert!(matches!(records[1], IfaceResponse::Iface(info) if info.name.as_str() == "lo"));
    assert!(matches!(records[2], IfaceResponse::Iface(info) if info.name.as_str() == "eth0"));
}

#[test]
fn a_truncated_stream_is_eproto_not_a_partial_list() {
    let mut buffer = encode(&[
        IfaceResponse::Count { count: 1 },
        IfaceResponse::Iface(iface("eth0", [10, 0, 2, 15])),
    ]);
    buffer.pop();
    assert_eq!(split_responses(&buffer), Err(Errno::EPROTO));
}

#[test]
fn a_single_record_still_splits() {
    let buffer = encode(&[IfaceResponse::Count { count: 0 }]);
    assert_eq!(
        split_responses(&buffer),
        Ok(alloc::vec![IfaceResponse::Count { count: 0 }])
    );
}

/// `raven-evq-core` readable bit, the mask `FakeSys::ready` delivers.
const EV_READABLE: u32 = 1;
/// A hard `RLIMIT_NOFILE` far larger than the descriptors the test installs.
const HARD_NOFILE: u32 = 1_000_000;

/// Run one wait over `items` ready sockets with `HARD_NOFILE` and report
/// `(ready count, fd-table slot visits)`.
fn socket_wait_slot_visits(items: usize) -> (usize, u64) {
    let platform = Platform::new(FakeSys::new());
    platform.set_nofile_limits(256, HARD_NOFILE);
    let mut wait_items = Vec::new();
    for index in 0..items {
        let handle = Handle(0x400 + index as u32);
        platform
            .install(handle, OfdKind::Socket, 2, None, false)
            .expect("socket fd");
        platform.backend().ready(handle, EV_READABLE);
        wait_items.push(WaitItem {
            sock: Sock(handle.0),
            want_read: true,
            ..WaitItem::default()
        });
    }
    // Unrelated descriptors after the sockets: a whole-table walk visits every one.
    for index in 0..64 {
        platform
            .install(Handle(0x8000 + index), OfdKind::File, 2, None, false)
            .expect("file fd");
    }
    let backend = PlatformBackend::new(&platform);
    let before = platform.fd_table_slot_visits();
    let ready = backend.wait(&mut wait_items, Some(0)).expect("wait");
    assert!(wait_items.iter().all(|item| item.got_read));
    (ready, platform.fd_table_slot_visits() - before)
}

#[test]
fn one_socket_wait_does_not_scan_the_whole_fd_table() {
    let (ready, visited) = socket_wait_slot_visits(1);
    assert_eq!(ready, 1);
    assert!(
        visited < u64::from(HARD_NOFILE),
        "one socket wait walked {visited} fd slots, the whole hard-limit table"
    );
    assert_eq!(
        visited, 0,
        "one socket wait must resolve only its endpoint, not walk unrelated fd slots"
    );
}

#[test]
fn socket_wait_scan_is_linear_in_wait_items() {
    // LC-33: M wait items cost O(M), not M times the fd hard limit.
    let (one_ready, one_visits) = socket_wait_slot_visits(1);
    let (many_ready, many_visits) = socket_wait_slot_visits(8);
    assert_eq!(one_ready, 1);
    assert_eq!(many_ready, 8);
    assert_eq!(one_visits, 0);
    assert_eq!(
        many_visits, 0,
        "eight wait items must not multiply a whole-table fd walk"
    );
}
