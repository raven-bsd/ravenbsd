// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Per-socket IPv4 TOS reaches the transmitted IPv4 header for TCP and UDP.

#![cfg(feature = "testutil")]

use raven_tcpip::{Instant, IpAddr, Ipv4Addr, Ipv4Config, Stack, StackConfig};
use raven_tcpip_sim::{Direction, Link, LinkConfig};
use raven_tcpip_wire::ethernet::{EtherType, EthernetFrame};
use raven_tcpip_wire::ipv4::Ipv4Packet;

const A: [u8; 4] = [192, 0, 2, 1];
const B: [u8; 4] = [192, 0, 2, 2];
const AMAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];
const BMAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x02];

fn address(octets: [u8; 4]) -> Ipv4Addr {
    Ipv4Addr::new(octets)
}

fn pair() -> (
    Link,
    Stack<raven_tcpip_sim::Endpoint>,
    Stack<raven_tcpip_sim::Endpoint>,
) {
    let (a_device, b_device) = Link::new(LinkConfig::default(), 73);
    let link = a_device.link();
    let mut a = Stack::new(a_device, StackConfig::default(), 1, Instant::ZERO);
    let mut b = Stack::new(b_device, StackConfig::default(), 2, Instant::ZERO);
    for (stack, local, remote, remote_mac) in [(&mut a, A, B, BMAC), (&mut b, B, A, AMAC)] {
        stack
            .set_ipv4(Ipv4Config {
                addr: address(local),
                prefix_len: 24,
                gateway: None,
            })
            .expect("set_ipv4");
        stack.test_insert_neighbor(address(remote), remote_mac, Instant::ZERO, 60_000);
    }
    (link, a, b)
}

fn drive(a: &mut Stack<raven_tcpip_sim::Endpoint>, b: &mut Stack<raven_tcpip_sim::Endpoint>) {
    for time in [0, 50, 100, 150, 200] {
        let now = Instant::from_millis(time);
        a.poll(now);
        b.poll(now);
    }
}

fn ipv4_tos(link: &Link, direction: Direction, protocol: u8) -> Vec<u8> {
    link.trace()
        .entries()
        .iter()
        .filter(|entry| entry.direction == direction)
        .filter_map(|entry| {
            let ethernet = EthernetFrame::parse(&entry.bytes).ok()?;
            if ethernet.ether_type() != EtherType::Ipv4 {
                return None;
            }
            let ipv4 = Ipv4Packet::parse(ethernet.payload()).ok()?;
            (ipv4.protocol() == protocol).then(|| (ipv4.dscp() << 2) | ipv4.ecn())
        })
        .collect()
}

#[test]
fn tcp_syn_and_data_carry_the_socket_tos() {
    let (link, mut a, mut b) = pair();
    b.tcp_listen(80, 4).expect("listen");
    let client = a
        .tcp_connect_with_tos((IpAddr::V4(address(B)), 80), Some(40_000), 184)
        .expect("connect");
    drive(&mut a, &mut b);
    let syn = ipv4_tos(&link, Direction::AtoB, 6);
    assert_eq!(syn.first().copied(), Some(184), "SYN header TOS");

    a.send(client, b"ssh").expect("send");
    drive(&mut a, &mut b);
    let all = ipv4_tos(&link, Direction::AtoB, 6);
    assert!(all.len() >= 2, "expected SYN and data segments");
    assert!(
        all.iter().all(|tos| *tos == 184),
        "client packets must carry TOS 184: {all:?}"
    );
    let server = ipv4_tos(&link, Direction::BtoA, 6);
    assert!(
        !server.is_empty() && server.iter().all(|tos| *tos == 0),
        "unset peer TOS must stay zero: {server:?}"
    );
}

#[test]
fn udp_datagrams_carry_the_socket_tos() {
    let (link, mut a, _b) = pair();
    let socket = a.udp_bind(40_000).expect("udp bind");
    a.set_ip_tos(socket, 184).expect("set tos");
    a.udp_send_to(socket, b"dns", (address(B), 53))
        .expect("udp send");
    assert_eq!(ipv4_tos(&link, Direction::AtoB, 17), vec![184]);
}
