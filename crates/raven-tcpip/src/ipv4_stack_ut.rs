// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::{LoopbackDevice, StackConfig};

const LOCAL: Ipv4Addr = Ipv4Addr::new([192, 0, 2, 1]);
const PEER: Ipv4Addr = Ipv4Addr::new([192, 0, 2, 2]);
const FIRST: [u8; 6] = [2, 0, 0, 0, 0, 2];
const SECOND: [u8; 6] = [2, 0, 0, 0, 0, 3];

fn stack() -> Stack<LoopbackDevice> {
    let mut stack = Stack::new(
        LoopbackDevice::new(),
        StackConfig::default(),
        0,
        Instant::ZERO,
    );
    stack
        .set_ipv4(Ipv4Config {
            addr: LOCAL,
            prefix_len: 24,
            gateway: None,
        })
        .unwrap();
    stack
}

fn reply(stack: &mut Stack<LoopbackDevice>, mac: [u8; 6], now: Instant) {
    let mut bytes = [0; 28];
    ArpBuilder::new(
        &mut bytes,
        2,
        MacAddr::new(mac),
        to_wire(PEER),
        MacAddr::new(stack.device.capabilities().hardware_addr.unwrap()),
        to_wire(LOCAL),
    )
    .unwrap()
    .finish();
    stack.handle_arp(&bytes, now);
}

#[test]
fn second_arp_reply_cannot_replace_or_extend_a_completed_resolution() {
    let mut stack = stack();
    stack.send_ipv4(b"queued", PEER, 17, 0).unwrap();
    // Pi trace: two directed replies at +1.769 and +125.841 ms.
    reply(&mut stack, FIRST, Instant::from_millis(2));
    let expires = stack.neighbors().get(PEER).unwrap().expires;
    for ms in [2, 126] {
        reply(&mut stack, SECOND, Instant::from_millis(ms));
        let entry = stack.neighbors().get(PEER).unwrap();
        assert_eq!(entry.mac, Some(FIRST));
        assert_eq!(entry.expires, expires);
        assert!(!entry.has_queued());
    }
}

#[test]
fn unsolicited_arp_reply_cannot_create_or_revive_a_mapping() {
    let mut stack = stack();
    reply(&mut stack, FIRST, Instant::ZERO);
    assert!(stack.neighbors().get(PEER).is_none());
    stack.test_insert_neighbor(PEER, FIRST, Instant::ZERO, 10);
    let expired = Instant::from_millis(10);
    reply(&mut stack, FIRST, expired);
    assert!(!stack.neighbors().get(PEER).unwrap().is_resolved(expired));
}

#[test]
fn matching_reply_refreshes_a_live_mapping() {
    let mut stack = stack();
    stack.test_insert_neighbor(PEER, FIRST, Instant::ZERO, 10);
    reply(&mut stack, FIRST, Instant::from_millis(9));
    let entry = stack.neighbors().get(PEER).unwrap();
    assert!(entry.is_resolved(Instant::from_millis(10)));
    assert_eq!(entry.mac, Some(FIRST));
}
